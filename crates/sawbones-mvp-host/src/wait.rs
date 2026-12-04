//! `wait_for`: block until a condition holds, or a timeout (T.R.I.A.G.E.
//! design, section 11, "Waits"; section 14 for the 110 s cap).
//!
//! **Phase A builds one condition kind**: a numeric comparison on an
//! instrument channel served by a driver compiled into this repository,
//! holding for `for_ms` on fresh readings. Cursor conditions follow #413;
//! jobs, approvals and persons come with their phases. Cancelling a running
//! wait is not built.
//!
//! ## Semantics
//!
//! - A condition holds only on a **fresh** reading: the instrument is
//!   serving and the channel is not past its stale bound. A stale or absent
//!   sample counts as not holding and resets `for_ms`.
//! - `for_ms`: the condition held on every fresh reading the host received
//!   from the first one that held to the latest, and the span between their
//!   receive times is at least `for_ms`. A reading that does not hold, or a
//!   stale or absent sample, starts the span again. A check looks at every
//!   reading received since the last one (up to the history the host keeps),
//!   so a check interval longer than the poll period cannot hide one.
//! - The first condition (lowest index) that holds wins.
//! - A timeout is a normal result: the state of every condition, not an
//!   error.
//! - Every line that shows a device value, and the met or not-met outcome
//!   (derived from one), is reported to the taint latch with
//!   `Origin::Device`, as `read` does (design section 8, the coded rule
//!   through phase E).
//!
//! ## Never blocking the bench
//!
//! - **Sim**: each check advances the simulated clock one poll period
//!   through the bench's own catch-up. No real sleep; the deadline is in
//!   simulated time.
//! - **Live** (`saw-bench` on stdio, one process): real sleeps between ticks.
//! - **Served** (the daemon): the bench thread never waits. The connection
//!   thread runs [`drive`]: it sends the bench thread short check requests
//!   ([`check`], one quick call each), sleeps between them on its own thread
//!   and keeps the wait's state (held-since times, which readings it has
//!   seen) itself. The bench thread ticks on its own schedule, and no wait
//!   opens a port. The final result is built on the bench thread, under the
//!   principal's latch, as any call's is.

use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use sawbones_mcp::sterile::{is_design_decimal, Sterile};
use sawbones_mcp::{Envelope, Progress, ToolResult};
use sawbones_reading::{Unit, UtcNanos};
use sawbones_supervisor::Origin;

use crate::config::Kind;
use crate::host::Host;
use crate::shape::Vocab;
use crate::store::decimal::{cmp_dec, parse as parse_dec};
use crate::tools::{
    dec_text, failure, output_schema, s_array, s_dec_or_null, s_object, s_source_or_null, s_uint,
    s_uint_or_null, s_unit_or_null, s_version, s_word, unit_text, version_line, Bench,
};

/// Most conditions in one call.
pub const MAX_CONDITIONS: usize = 4;
/// The timeout when none is given, in seconds.
pub const DEFAULT_TIMEOUT_S: u64 = 30;
/// The longest a call waits, in seconds (design section 11).
pub const MAX_TIMEOUT_S: u64 = 110;
/// The longest `for_ms`.
pub const MAX_FOR_MS: u64 = 110_000;
/// The least time between two progress notifications.
pub const PROGRESS_EVERY_MS: u64 = 5_000;
/// The shortest time between two checks while served or live.
const MIN_CHECK_MS: u64 = 200;
/// The longest.
const MAX_CHECK_MS: u64 = 1_000;

/// The codes a refusal carries in `error.code`.
pub const ERROR_CODES: [&str; 6] = [
    "invalid_arguments",
    "timeout_out_of_range",
    "bad_decimal",
    "unknown_source",
    "not_in_this_phase",
    "cursor_not_built",
];

/// A refusal: a code and a host-written reason. Never the client's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// One of [`ERROR_CODES`].
    pub code: &'static str,
    /// Host-written.
    pub reason: &'static str,
}

const fn refuse(code: &'static str, reason: &'static str) -> Refusal {
    Refusal { code, reason }
}

const TAKES: &str = "invalid arguments for wait_for: it takes any (1 to 4 conditions), timeout_s (1 to 110) and response_format, and no other field; a condition takes source, cmp, value or low and high, and for_ms";

fn invalid() -> Refusal {
    refuse("invalid_arguments", TAKES)
}

/// How a reading is compared with the limit(s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    /// Less than `value`.
    Lt,
    /// Less than or equal to `value`.
    Le,
    /// Greater than `value`.
    Gt,
    /// Greater than or equal to `value`.
    Ge,
    /// From `low` to `high`, both included.
    Between,
    /// Below `low` or above `high`.
    Outside,
}

impl Cmp {
    fn parse(s: &str) -> Option<Cmp> {
        Some(match s {
            "lt" => Cmp::Lt,
            "le" => Cmp::Le,
            "gt" => Cmp::Gt,
            "ge" => Cmp::Ge,
            "between" => Cmp::Between,
            "outside" => Cmp::Outside,
            _ => return None,
        })
    }

    /// The closed word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Cmp::Lt => "lt",
            Cmp::Le => "le",
            Cmp::Gt => "gt",
            Cmp::Ge => "ge",
            Cmp::Between => "between",
            Cmp::Outside => "outside",
        }
    }

    const fn two_limits(self) -> bool {
        matches!(self, Cmp::Between | Cmp::Outside)
    }
}

/// A numeric condition on an instrument channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numeric {
    /// `<instrument>/<channel>`, shaped as a source id.
    pub source: String,
    /// The comparison.
    pub cmp: Cmp,
    /// The limit of `lt`, `le`, `gt`, `ge`: a design decimal.
    pub value: Option<String>,
    /// The lower limit of `between`, `outside`.
    pub low: Option<String>,
    /// The upper limit of `between`, `outside`.
    pub high: Option<String>,
    /// How long it must have held, in milliseconds.
    pub for_ms: u64,
}

impl Numeric {
    /// Whether the reading text `reading` satisfies the comparison. Exact:
    /// decimals are compared digit by digit, never as doubles.
    fn holds(&self, reading: &str) -> bool {
        use std::cmp::Ordering::{Equal, Greater, Less};
        let x = parse_dec(reading);
        let against = |limit: &Option<String>| limit.as_deref().map(|l| cmp_dec(&x, &parse_dec(l)));
        match self.cmp {
            Cmp::Lt => against(&self.value) == Some(Less),
            Cmp::Le => matches!(against(&self.value), Some(Less | Equal)),
            Cmp::Gt => against(&self.value) == Some(Greater),
            Cmp::Ge => matches!(against(&self.value), Some(Greater | Equal)),
            Cmp::Between => {
                matches!(against(&self.low), Some(Greater | Equal))
                    && matches!(against(&self.high), Some(Less | Equal))
            }
            Cmp::Outside => {
                against(&self.low) == Some(Less) || against(&self.high) == Some(Greater)
            }
        }
    }
}

/// One condition of `any`. A kind is one variant: the cursor condition
/// (`{changed: "c-..."}`, #413) is another, a few lines here and in
/// [`parse_condition`], [`Condition::source`] and [`Waiter::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// A numeric comparison on an instrument channel.
    Numeric(Numeric),
    // TODO(#413): `Changed(String)`, a cursor key, judged by
    // `Bench::changes_since` once the orient thread's `changes.rs` lands.
}

impl Condition {
    fn source(&self) -> &str {
        match self {
            Condition::Numeric(n) => &n.source,
        }
    }

    fn for_ms(&self) -> u64 {
        match self {
            Condition::Numeric(n) => n.for_ms,
        }
    }
}

/// A parsed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// The conditions, in the order given.
    pub conds: Vec<Condition>,
    /// The limit, in milliseconds.
    pub timeout_ms: u64,
    /// `response_format: "detailed"`.
    pub detailed: bool,
}

impl Spec {
    /// The source of each condition.
    #[must_use]
    pub fn sources(&self) -> Vec<String> {
        self.conds.iter().map(|c| c.source().to_owned()).collect()
    }
}

/// Whether `s` is shaped like a source id: `<instrument>/<channel>`, the
/// pattern the output schema declares.
fn source_shaped(s: &str) -> bool {
    s.split_once('/').is_some_and(|(a, b)| {
        !a.is_empty()
            && a.len() <= 32
            && a.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
            && !b.is_empty()
            && b.len() <= 31
            && b.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    })
}

fn decimal(v: &Value) -> Result<String, Refusal> {
    match v {
        Value::String(s) if is_design_decimal(s) => Ok(s.clone()),
        _ => Err(refuse(
            "bad_decimal",
            "a limit is a decimal string such as \"0.500\": no leading +, no exponent, never a JSON number",
        )),
    }
}

/// A required limit: missing is `invalid_arguments`, malformed `bad_decimal`.
fn required(m: &Map<String, Value>, key: &str) -> Result<String, Refusal> {
    decimal(m.get(key).ok_or_else(invalid)?)
}

fn parse_condition(v: &Value) -> Result<Condition, Refusal> {
    let Value::Object(m) = v else {
        return Err(invalid());
    };
    // The kind is the key it is named by. A kind not built here is refused
    // with its own code before anything else in it is looked at.
    let kinds = ["source", "changed", "job", "approval", "person"];
    let named: Vec<&str> = kinds.into_iter().filter(|k| m.contains_key(*k)).collect();
    match named.as_slice() {
        ["source"] => {}
        ["changed"] => {
            // TODO(#413): parse the cursor key and judge it with
            // `Bench::changes_since` once the orient thread merges it.
            return Err(refuse(
                "cursor_not_built",
                "a changed-since-cursor condition is not built yet; use a numeric condition",
            ));
        }
        ["job" | "approval" | "person"] => {
            return Err(refuse(
                "not_in_this_phase",
                "job, approval and person conditions are not built in this phase; only a numeric condition on an instrument channel is",
            ));
        }
        _ => return Err(invalid()),
    }
    if m.keys().any(|k| {
        !matches!(
            k.as_str(),
            "source" | "cmp" | "value" | "low" | "high" | "for_ms"
        )
    }) {
        return Err(invalid());
    }
    let source =
        match m.get("source") {
            Some(Value::String(s)) if source_shaped(s) => s.clone(),
            Some(Value::String(_)) => return Err(refuse(
                "unknown_source",
                "no instrument channel has that source id; call inventory or read for the sources",
            )),
            _ => return Err(invalid()),
        };
    let cmp = m
        .get("cmp")
        .and_then(Value::as_str)
        .and_then(Cmp::parse)
        .ok_or_else(invalid)?;
    let for_ms = match m.get("for_ms") {
        None => 0,
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= MAX_FOR_MS)
            .ok_or_else(invalid)?,
    };
    let (value, low, high) = if cmp.two_limits() {
        if m.contains_key("value") {
            return Err(invalid());
        }
        let (low, high) = (required(m, "low")?, required(m, "high")?);
        if cmp_dec(&parse_dec(&low), &parse_dec(&high)) == std::cmp::Ordering::Greater {
            return Err(invalid());
        }
        (None, Some(low), Some(high))
    } else {
        if m.contains_key("low") || m.contains_key("high") {
            return Err(invalid());
        }
        (Some(required(m, "value")?), None, None)
    };
    Ok(Condition::Numeric(Numeric {
        source,
        cmp,
        value,
        low,
        high,
        for_ms,
    }))
}

/// Reads the arguments of a call.
///
/// # Errors
///
/// A [`Refusal`] with the code the design names for the fault.
pub fn parse(arguments: &Value) -> Result<Spec, Refusal> {
    let Value::Object(m) = arguments else {
        return Err(invalid());
    };
    if m.keys()
        .any(|k| !matches!(k.as_str(), "any" | "timeout_s" | "response_format"))
    {
        return Err(invalid());
    }
    let Some(Value::Array(any)) = m.get("any") else {
        return Err(invalid());
    };
    if any.is_empty() || any.len() > MAX_CONDITIONS {
        return Err(invalid());
    }
    let timeout_s = match m.get("timeout_s") {
        None => DEFAULT_TIMEOUT_S,
        Some(v) => {
            if let Some(n) = v.as_i64() {
                u64::try_from(n)
                    .ok()
                    .filter(|n| (1..=MAX_TIMEOUT_S).contains(n))
                    .ok_or(refuse(
                        "timeout_out_of_range",
                        "timeout_s is 1 to 110 seconds; for a longer wait, call again",
                    ))?
            } else if v.is_u64() {
                return Err(refuse(
                    "timeout_out_of_range",
                    "timeout_s is 1 to 110 seconds; for a longer wait, call again",
                ));
            } else {
                return Err(invalid());
            }
        }
    };
    let detailed = match m.get("response_format") {
        None => false,
        Some(Value::String(s)) if s == "concise" => false,
        Some(Value::String(s)) if s == "detailed" => true,
        Some(_) => return Err(invalid()),
    };
    let conds = any
        .iter()
        .map(parse_condition)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Spec {
        conds,
        timeout_ms: timeout_s * 1000,
        detailed,
    })
}

// ---- samples --------------------------------------------------------------

/// How current a sample is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// The instrument is serving and the channel is within its stale bound.
    Fresh,
    /// There is a last reading, but the instrument is withheld or the
    /// channel is overdue.
    Stale,
    /// The instrument has no reading yet.
    Absent,
}

impl Freshness {
    const fn word(self) -> &'static str {
        match self {
            Freshness::Fresh => "fresh",
            Freshness::Stale => "stale",
            Freshness::Absent => "absent",
        }
    }
}

/// A channel's newest reading.
#[derive(Debug, Clone)]
pub struct Latest {
    /// The value as the instrument wrote it.
    pub value: String,
    /// Its unit.
    pub unit: Option<Unit>,
    /// When the host received it, in nanoseconds since the epoch.
    pub received_ns: i64,
}

/// What one check saw of one source.
#[derive(Debug, Clone)]
pub struct Sample {
    /// How current it is.
    pub state: Freshness,
    /// The instrument's poll period, for pacing the checks.
    pub poll_ms: u64,
    /// The newest reading.
    pub latest: Option<Latest>,
    /// How old the newest reading is.
    pub age_ms: Option<u64>,
    /// While fresh: the readings to judge, oldest first (receive time in
    /// nanoseconds, value text): those received after the last one a check
    /// judged, or just the newest on the first check.
    pub new: Vec<(i64, String)>,
}

fn ms(nanos: i64) -> u64 {
    u64::try_from(nanos.max(0) / 1_000_000).unwrap_or(u64::MAX)
}

fn sample(host: &Host, source: &str, since: Option<i64>) -> Option<Sample> {
    let (instrument, _) = source.split_once('/')?;
    let slot = host.slot(instrument)?;
    // A tap serves counters, not measurements of the bench; what it hears
    // never reaches a condition.
    if slot.config().kind == Kind::SerialTap {
        return None;
    }
    let poll_ms = slot.config().poll_ms;
    let Some(channel) = slot.channels().get(source) else {
        // An instrument with no reading at all has no channels yet: absent.
        // One with channels but not this one has no such source.
        return slot.channels().is_empty().then_some(Sample {
            state: Freshness::Absent,
            poll_ms,
            latest: None,
            age_ms: None,
            new: Vec::new(),
        });
    };
    let Some(r) = channel.latest() else {
        return Some(Sample {
            state: Freshness::Absent,
            poll_ms,
            latest: None,
            age_ms: None,
            new: Vec::new(),
        });
    };
    let now = host.now();
    let fresh = slot.is_serving() && !slot.stale_channels(now).iter().any(|(s, _)| s == source);
    let received_ns = r.received_at().as_unix_nanos();
    let new = if !fresh {
        Vec::new()
    } else if let Some(since) = since {
        channel
            .history()
            .iter()
            .filter(|h| h.received_at().as_unix_nanos() > since)
            .map(|h| (h.received_at().as_unix_nanos(), h.value().text().to_owned()))
            .collect()
    } else {
        vec![(received_ns, r.value().text().to_owned())]
    };
    Some(Sample {
        state: if fresh {
            Freshness::Fresh
        } else {
            Freshness::Stale
        },
        poll_ms,
        latest: Some(Latest {
            value: r.value().text().to_owned(),
            unit: r.unit().cloned(),
            received_ns,
        }),
        age_ms: Some(ms(now.nanos_since(r.received_at()))),
        new,
    })
}

/// One quick look at every source, against the host as it is now. `since`
/// is, per source, the receive time of the last reading an earlier check
/// judged. Nothing here waits, ticks or opens anything.
///
/// # Errors
///
/// The index of the first source that is not an instrument channel of a
/// driver compiled into this host.
pub fn check(host: &Host, sources: &[String], since: &[Option<i64>]) -> Result<Vec<Sample>, usize> {
    sources
        .iter()
        .enumerate()
        .map(|(i, s)| sample(host, s, since.get(i).copied().flatten()).ok_or(i))
        .collect()
}

/// How long to sleep between two checks: the longest poll period of the
/// sources, within [`MIN_CHECK_MS`] and [`MAX_CHECK_MS`].
fn check_period_ms(samples: &[Sample]) -> u64 {
    samples
        .iter()
        .map(|s| s.poll_ms)
        .max()
        .unwrap_or(0)
        .clamp(MIN_CHECK_MS, MAX_CHECK_MS)
}

// ---- the wait's state -----------------------------------------------------

#[derive(Debug, Clone, Default)]
struct CondState {
    /// The receive time of the last reading judged.
    seen_ns: Option<i64>,
    /// The receive time of the first reading of the current run that held.
    held_since: Option<i64>,
    holds: bool,
    held_ms: u64,
    last: Option<Sample>,
}

/// What a wait knows between checks. Lives where the wait runs: in the loop
/// of [`run`], or on the connection thread in [`drive`].
#[derive(Debug, Clone, Default)]
pub struct Waiter {
    conds: Vec<CondState>,
}

/// Where a wait ended, and each condition's state at that moment.
#[derive(Debug, Clone)]
pub struct Report {
    /// The index of the condition that held, if one did.
    pub met: Option<usize>,
    /// How long the wait took, in milliseconds (at most the limit).
    pub waited_ms: u64,
    /// Each condition's last sample, whether it holds and how long it has
    /// held.
    pub conds: Vec<CondReport>,
}

/// One condition's state in a [`Report`].
#[derive(Debug, Clone)]
pub struct CondReport {
    /// The last sample; `None` if none was taken.
    pub sample: Option<Sample>,
    /// Whether it held at the last reading judged.
    pub holds: bool,
    /// The span it has held, in milliseconds.
    pub held_ms: u64,
}

impl Waiter {
    /// A wait on `n` conditions, having seen nothing.
    #[must_use]
    pub fn new(n: usize) -> Waiter {
        Waiter {
            conds: vec![CondState::default(); n],
        }
    }

    /// Per condition, the receive time of the last reading judged: what the
    /// next [`check`] is given.
    #[must_use]
    pub fn since(&self) -> Vec<Option<i64>> {
        self.conds.iter().map(|c| c.seen_ns).collect()
    }

    /// Takes one check's samples. Returns the first condition that holds
    /// (and has held for its `for_ms`), if any.
    pub fn step(&mut self, spec: &Spec, samples: Vec<Sample>) -> Option<usize> {
        let mut met: Option<usize> = None;
        for (i, (st, s)) in self.conds.iter_mut().zip(samples).enumerate() {
            let Some(cond) = spec.conds.get(i) else {
                continue;
            };
            let Condition::Numeric(n) = cond;
            if s.state == Freshness::Fresh {
                for (t, v) in &s.new {
                    st.seen_ns = Some(*t);
                    if n.holds(v) {
                        let since = *st.held_since.get_or_insert(*t);
                        st.holds = true;
                        st.held_ms = ms(t.saturating_sub(since));
                        if st.held_ms >= cond.for_ms() {
                            met = met.or(Some(i));
                            break;
                        }
                    } else {
                        st.held_since = None;
                        st.holds = false;
                        st.held_ms = 0;
                    }
                }
            } else {
                st.held_since = None;
                st.holds = false;
                st.held_ms = 0;
            }
            st.last = Some(s);
        }
        met
    }

    /// The state now, for the result.
    #[must_use]
    pub fn report(&self, met: Option<usize>, waited_ms: u64) -> Report {
        Report {
            met,
            waited_ms,
            conds: self
                .conds
                .iter()
                .map(|c| CondReport {
                    sample: c.last.clone(),
                    holds: c.holds,
                    held_ms: c.held_ms,
                })
                .collect(),
        }
    }
}

// ---- the result -----------------------------------------------------------

fn cmp_text(n: &Numeric) -> String {
    let limit = |l: &Option<String>| l.clone().unwrap_or_default();
    match n.cmp {
        Cmp::Lt => format!("< {}", limit(&n.value)),
        Cmp::Le => format!("<= {}", limit(&n.value)),
        Cmp::Gt => format!("> {}", limit(&n.value)),
        Cmp::Ge => format!(">= {}", limit(&n.value)),
        Cmp::Between => format!(
            "between {} and {}, both included",
            limit(&n.low),
            limit(&n.high)
        ),
        Cmp::Outside => format!("outside {} to {}", limit(&n.low), limit(&n.high)),
    }
}

fn unit_value(v: &Vocab, u: Option<&Unit>) -> Sterile {
    match u {
        None => Sterile::null(),
        Some(u) => {
            Sterile::member(&v.units, u.as_str()).unwrap_or_else(|| Sterile::word("unknown"))
        }
    }
}

fn limit_value(l: &Option<String>) -> Sterile {
    l.as_deref()
        .and_then(Sterile::decimal)
        .unwrap_or_else(Sterile::null)
}

fn capped(text: &str) -> Sterile {
    crate::shape::format_decimal_marked(text)
        .and_then(|(d, _)| Sterile::decimal(&d))
        .unwrap_or_else(Sterile::null)
}

fn capped_rounded(text: &str) -> bool {
    crate::shape::format_decimal_marked(text).is_some_and(|(_, r)| r)
}

/// The refusal as a result: coded, host-written.
fn refused(r: &Refusal) -> Envelope {
    failure("wait_for", r.code, r.reason)
}

/// The result of a wait that ended: the text half, then the structured
/// half, with the device values and the outcome reported to the latch.
pub(crate) fn render(bench: &mut Bench, spec: &Spec, report: &Report) -> Envelope {
    // The version is the bench's own, as bench_status gives it: what the wait
    // watched is the bench, and the ledger is only looked up here.
    let (token, version) = bench.bench_version();
    let (latch, vocab) = bench.wait_parts();
    let claimed = report
        .conds
        .iter()
        .any(|c| c.sample.as_ref().is_some_and(|s| s.latest.is_some()));
    let mut env = Envelope::default();
    let mut put = |env: &mut Envelope, line: String| {
        if claimed {
            env.claim(latch, Origin::Device, line);
        } else {
            env.host(line);
        }
    };
    put(
        &mut env,
        match report.met {
            Some(i) => format!("met: {i}, waited {} ms", report.waited_ms),
            None => format!(
                "timed_out, waited {} ms of {} ms; no condition held",
                report.waited_ms, spec.timeout_ms
            ),
        },
    );
    env.host(version_line(&token, "bench", true));
    let mut typed: Vec<Sterile> = Vec::new();
    for (i, (cond, state)) in spec.conds.iter().zip(&report.conds).enumerate() {
        let Condition::Numeric(n) = cond;
        let sample = state.sample.as_ref();
        let latest = sample.and_then(|s| s.latest.as_ref());
        let freshness = sample.map_or(Freshness::Absent, |s| s.state);
        let last = latest.map_or_else(
            || "no reading".to_owned(),
            |l| {
                format!(
                    "last {} {}",
                    dec_text(&l.value),
                    unit_text(vocab, l.unit.as_ref())
                )
            },
        );
        let age = sample
            .and_then(|s| s.age_ms)
            .map_or_else(String::new, |a| format!(", {a} ms ago"));
        let mut line = format!(
            "condition {i}: {} {}, for {} ms: {last}{age}, {}, {}, held {} ms",
            n.source,
            cmp_text(n),
            n.for_ms,
            freshness.word(),
            if state.holds {
                "holds"
            } else {
                "does not hold"
            },
            state.held_ms
        );
        if spec.detailed {
            if let (Some(l), Some(s)) = (latest, sample) {
                line.push_str(&format!(
                    "; received {}, polled every {} ms",
                    UtcNanos::from_unix_nanos(l.received_ns).to_rfc3339(),
                    s.poll_ms
                ));
            }
        }
        put(&mut env, line);
        typed.push(Sterile::object(vec![
            ("index", Sterile::uint(i as u64)),
            (
                "source",
                Sterile::joined(&vocab.names, &vocab.channels, &n.source)
                    .unwrap_or_else(Sterile::null),
            ),
            ("cmp", Sterile::word(n.cmp.word())),
            ("value", limit_value(&n.value)),
            ("low", limit_value(&n.low)),
            ("high", limit_value(&n.high)),
            ("for_ms", Sterile::uint(n.for_ms)),
            ("v", latest.map_or_else(Sterile::null, |l| capped(&l.value))),
            (
                "rounded",
                Sterile::flag(latest.is_some_and(|l| capped_rounded(&l.value))),
            ),
            (
                "u",
                latest.map_or_else(Sterile::null, |l| unit_value(vocab, l.unit.as_ref())),
            ),
            (
                "age_ms",
                sample
                    .and_then(|s| s.age_ms)
                    .map_or_else(Sterile::null, Sterile::uint),
            ),
            ("state", Sterile::word(freshness.word())),
            ("holds", Sterile::flag(state.holds)),
            ("held_ms", Sterile::uint(state.held_ms)),
        ]));
    }
    let data = Sterile::object(vec![
        (
            "outcome",
            Sterile::word(if report.met.is_some() {
                "met"
            } else {
                "timed_out"
            }),
        ),
        (
            "met",
            report
                .met
                .map_or_else(Sterile::null, |i| Sterile::uint(i as u64)),
        ),
        ("waited_ms", Sterile::uint(report.waited_ms)),
        ("timeout_ms", Sterile::uint(spec.timeout_ms)),
        ("conditions", Sterile::list(typed)),
        ("version", version),
    ]);
    if claimed {
        env.structured_claim(latch, Origin::Device, data);
    } else {
        env.structured_host(data);
    }
    env
}

/// The result of a served wait, built on the bench thread under the
/// principal's latch.
pub(crate) fn render_outcome(
    bench: &mut Bench,
    outcome: &Result<(Spec, Report), Refusal>,
) -> Envelope {
    match outcome {
        Ok((spec, report)) => render(bench, spec, report),
        Err(r) => refused(r),
    }
}

fn progress_message(waited_ms: u64, timeout_ms: u64) -> String {
    format!(
        "waiting: {} of {} s used, no condition has held yet",
        waited_ms / 1000,
        timeout_ms / 1000
    )
}

// ---- running a wait -------------------------------------------------------

/// How a bench moves time while a wait runs on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitClock {
    /// Simulated: a check advances the clock one poll period.
    Sim,
    /// Real time, in one process: sleep, then tick.
    Live,
    /// The daemon's: the bench thread ticks itself; a wait never runs there.
    Served,
}

/// Runs the tool on a bench that owns its clock (sim and live). In served
/// mode a call that reaches the bench thread is one look, answered as a
/// wait that has not met anything: waits are driven from the connection
/// ([`drive`]), never here.
pub(crate) fn run(
    bench: &mut Bench,
    arguments: &Value,
    mut progress: Option<&mut dyn FnMut(Progress)>,
) -> Envelope {
    let spec = match parse(arguments) {
        Ok(s) => s,
        Err(r) => return refused(&r),
    };
    let sources = spec.sources();
    let mut waiter = Waiter::new(spec.conds.len());
    let began = bench.host().now();
    let mut reported = 0u64;
    loop {
        let waited = ms(bench.host().now().nanos_since(began)).min(spec.timeout_ms);
        let samples = match check(bench.host(), &sources, &waiter.since()) {
            Ok(s) => s,
            Err(_) => return refused(&unknown_source()),
        };
        let period = check_period_ms(&samples);
        let met = waiter.step(&spec, samples);
        if met.is_some() || waited >= spec.timeout_ms || bench.wait_clock() == WaitClock::Served {
            return render(bench, &spec, &waiter.report(met, waited));
        }
        if let Some(p) = progress.as_mut() {
            if waited.saturating_sub(reported) >= PROGRESS_EVERY_MS {
                reported = waited;
                p(Progress {
                    progress: waited,
                    total: spec.timeout_ms,
                    message: progress_message(waited, spec.timeout_ms),
                });
            }
        }
        bench.wait_advance(period.min(spec.timeout_ms - waited));
        // A step can overshoot the limit by less than a period: that
        // reading is past the deadline and is not judged.
        if ms(bench.host().now().nanos_since(began)) > spec.timeout_ms {
            return render(bench, &spec, &waiter.report(None, spec.timeout_ms));
        }
    }
}

const fn unknown_source() -> Refusal {
    refuse(
        "unknown_source",
        "no instrument channel has that source id; call inventory or read for the sources",
    )
}

/// What [`drive`] needs of the daemon's connection: two requests to the
/// bench thread, each one quick, and a sleep that watches for shutdown.
pub(crate) trait WaitPort {
    /// One [`check`] on the bench thread. `Err` is the error result to
    /// return as it is (the bench thread is gone or too slow).
    fn check(
        &mut self,
        sources: &[String],
        since: &[Option<i64>],
    ) -> Result<Result<Vec<Sample>, usize>, ToolResult>;

    /// Builds the final result on the bench thread, under the principal's
    /// latch.
    fn finish(&mut self, outcome: Result<(Spec, Report), Refusal>) -> ToolResult;

    /// Sleeps up to `d` (in real time). False if the daemon is stopping, and
    /// the wait should end with the state it has.
    fn pause(&mut self, d: Duration) -> bool;
}

/// Runs a wait from a connection thread of the daemon, in real time. The
/// bench thread is asked for short checks only and is never held.
pub(crate) fn drive(
    port: &mut dyn WaitPort,
    arguments: &Value,
    mut progress: Option<&mut dyn FnMut(Progress)>,
) -> ToolResult {
    let spec = match parse(arguments) {
        Ok(s) => s,
        Err(r) => return port.finish(Err(r)),
    };
    let sources = spec.sources();
    let mut waiter = Waiter::new(spec.conds.len());
    let began = Instant::now();
    let mut reported = 0u64;
    loop {
        let waited = u64::try_from(began.elapsed().as_millis())
            .unwrap_or(u64::MAX)
            .min(spec.timeout_ms);
        let samples = match port.check(&sources, &waiter.since()) {
            Ok(Ok(s)) => s,
            Ok(Err(_)) => return port.finish(Err(unknown_source())),
            Err(result) => return result,
        };
        let period = check_period_ms(&samples);
        let met = waiter.step(&spec, samples);
        if met.is_some() || waited >= spec.timeout_ms {
            return port.finish(Ok((spec, waiter.report(met, waited))));
        }
        if let Some(p) = progress.as_mut() {
            if waited.saturating_sub(reported) >= PROGRESS_EVERY_MS {
                reported = waited;
                p(Progress {
                    progress: waited,
                    total: spec.timeout_ms,
                    message: progress_message(waited, spec.timeout_ms),
                });
            }
        }
        if !port.pause(Duration::from_millis(period.min(spec.timeout_ms - waited))) {
            return port.finish(Ok((spec, waiter.report(None, waited))));
        }
    }
}

// ---- schemas --------------------------------------------------------------

const SOURCE_PATTERN: &str = "^[A-Za-z0-9_.-]{1,32}/[a-z0-9_]{1,31}$";
const DECIMAL_PATTERN: &str = "^-?(0|[1-9][0-9]*)(\\.[0-9]+)?$";

/// The input schema.
pub(crate) fn input_schema() -> Value {
    let decimal =
        |what: &str| json!({ "type": "string", "pattern": DECIMAL_PATTERN, "description": what });
    json!({
        "type": "object",
        "properties": {
            "any": {
                "type": "array",
                "minItems": 1,
                "maxItems": 4,
                "description": "One to four conditions; the call returns when the first holds.",
                "items": {
                    "type": "object",
                    "properties": {
                        "source": { "type": "string", "pattern": SOURCE_PATTERN, "description": "An instrument channel, <instrument>/<channel>, from read." },
                        "cmp": { "type": "string", "enum": ["lt", "le", "gt", "ge", "between", "outside"], "description": "lt, le, gt, ge compare with value; between (both limits included) and outside (below low or above high) use low and high." },
                        "value": decimal("The limit for lt, le, gt, ge: a decimal string such as \"0.500\"."),
                        "low": decimal("The lower limit for between and outside."),
                        "high": decimal("The upper limit for between and outside."),
                        "for_ms": { "type": "integer", "minimum": 0, "maximum": 110_000, "description": "How long the condition must have held on every fresh reading. Default 0." },
                    },
                    "required": ["source", "cmp"],
                    "additionalProperties": false,
                },
            },
            "timeout_s": { "type": "integer", "minimum": 1, "maximum": 110, "default": 30, "description": "Seconds to wait, 1 to 110." },
            "response_format": { "type": "string", "enum": ["concise", "detailed"], "description": "detailed adds when each last reading was received and the poll period." },
        },
        "required": ["any"],
        "additionalProperties": false,
    })
}

/// The tool's own fields of `structuredContent.saw`, and its own `tool` and
/// `error.code` words, which replace the common ones.
pub(crate) fn output_data() -> Value {
    json!({
        "tool": s_word(&["wait_for"]),
        "error": s_object(json!({ "code": s_word(&ERROR_CODES) }), &["code"]),
        "outcome": s_word(&["met", "timed_out"]),
        "met": s_uint_or_null(),
        "waited_ms": s_uint(),
        "timeout_ms": s_uint(),
        "version": s_version(),
        "conditions": s_array(s_object(
            json!({
                "index": s_uint(),
                "source": s_source_or_null(),
                "cmp": s_word(&["lt", "le", "gt", "ge", "between", "outside"]),
                "value": s_dec_or_null(),
                "low": s_dec_or_null(),
                "high": s_dec_or_null(),
                "for_ms": s_uint(),
                "v": s_dec_or_null(),
                "rounded": { "type": "boolean" },
                "u": s_unit_or_null(),
                "age_ms": s_uint_or_null(),
                "state": s_word(&["fresh", "stale", "absent"]),
                "holds": { "type": "boolean" },
                "held_ms": s_uint(),
            }),
            &["index", "source", "cmp", "value", "low", "high", "for_ms", "v", "rounded", "u", "age_ms", "state", "holds", "held_ms"],
        )),
    })
}

/// The full output schema.
pub(crate) fn output() -> Value {
    output_schema(output_data())
}
