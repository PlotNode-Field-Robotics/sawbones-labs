//! Captures: a job that records one instrument's sources and can carry its
//! own stop and mark conditions (design `docs/triage-ax-design.md` sections
//! 9.1 and 11; `docs/closed-vocabularies.md` sections 2 and 5; issue #451).
//!
//! **Stage 1 (this module): pure logic, no I/O.** It holds
//!
//! - the closed grammar of `capture.start` arguments and its refusals
//!   ([`parse`]), checked against a [`Catalog`] the caller supplies;
//! - the condition evaluator ([`Job::observe`]): `stop_when` ends the job,
//!   `mark_when` adds a time mark and carries on;
//! - the job table with `job-N` handles ([`JobStore`]): one capture per
//!   instrument, own jobs only, ids never reused.
//!
//! Nothing here reads an instrument. Samples are *pushed in* by whoever
//! drives the job, as [`Sample`]s, so a capture reads through the
//! instrument driver contract (`docs/driver-contract.md`) and never through a
//! built-in reader: a driver-backed source is one more caller of
//! [`Job::observe`]. Stage 2 wires `capture.start`, `capture.stop`,
//! `job.cancel` and `timemark.add` into the op table, `plan` and
//! `invoke_safe`.
//!
//! ## Rules (all from the design unless marked)
//!
//! - A condition only ever stops a capture or adds a mark. It switches
//!   nothing and is not a safety function (section 11).
//! - At most four conditions per job, `stop_when` and `mark_when` together.
//! - `cmp` is one of `lt`, `le`, `gt`, `ge` (closed vocabularies, question 2,
//!   suggested answer).
//! - A condition holds on a **fresh** sample only. A stale or absent sample
//!   counts as not holding and restarts `hold_ms` (as for `checks`; the
//!   suggested answer to question 3).
//! - `hold_ms`: it held on every fresh sample from the first that held to the
//!   latest, and the span between their times is at least `hold_ms`. `0`
//!   means the first holding sample.
//! - `within_ms` must be at least the source's period plus its latency or the
//!   start is refused (`within_too_short`). **Lead's reading, open to veto:**
//!   it is the longest the bench may take to act on a condition once it holds,
//!   so it is checked at plan time and shown there; it does not time the
//!   capture out.
//! - A `mark_when` fires once when its hold completes, and again only after it
//!   has stopped holding. It never fires per sample. At most
//!   [`MAX_MARKS`] marks per job; past that the job carries on and says so.
//! - **Mark names come from a closed grammar, never from the agent**
//!   (section 8): `c<i>.<n>`, the condition's index in the list given and how
//!   many times it has fired. The agent supplies no text that lands in a mark.
//! - Ending: `completed`, `stop_condition`, `stopped`, `cancelled`,
//!   `changed_at_panel` and `instrument_lost` (the word for a plain end is the
//!   suggested `completed`). What was captured before an end is kept; nothing
//!   after is mixed in.
//! - Job ids are `job-N`, never reused. The number comes from the bench-wide
//!   allocator that `operator.request` shares, passed to [`JobStore::start`];
//!   this module keeps no counter. **Jobs live in memory: a restart forgets
//!   them** (journaling the counter and the records is a follow-up, like holds
//!   and notes in `invoke`).
//!
//! **PROVISIONAL**, like the rest of the crate.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde_json::{Map, Value};

use sawbones_mcp::sterile::is_design_decimal;

use crate::store::decimal::{cmp_dec, parse as parse_dec};
use crate::wait::Cmp;

/// Most conditions in one capture, `stop_when` and `mark_when` together.
pub const MAX_CONDITIONS: usize = 4;
/// The longest capture, in seconds (eight hours).
pub const MAX_DURATION_S: u64 = 28_800;
/// The longest `within_ms`.
pub const MAX_WITHIN_MS: u64 = 60_000;
/// The longest `hold_ms`.
pub const MAX_HOLD_MS: u64 = 60_000;
/// The most marks one job keeps.
pub const MAX_MARKS: usize = 256;
/// The most sources one capture records.
pub const MAX_SOURCES: usize = 8;
/// The most jobs the table keeps, running and finished. Finished jobs are
/// dropped oldest first; a running job is never dropped.
pub const MAX_JOBS: usize = 256;

/// The codes a refusal of [`parse`] carries.
pub const ERROR_CODES: [&str; 9] = [
    "invalid_arguments",
    "not_in_vocabulary",
    "unknown_source",
    "bad_decimal",
    "rate_out_of_range",
    "duration_out_of_range",
    "too_many_conditions",
    "within_too_short",
    "limit_out_of_range",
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

/// Where a capture's samples come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The meter's own on-board log.
    OnboardLog,
    /// The host polls the instrument.
    HostPoll,
}

impl Mode {
    /// The closed word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Mode::OnboardLog => "onboard_log",
            Mode::HostPoll => "host_poll",
        }
    }

    fn parse(s: &str) -> Option<Mode> {
        match s {
            "onboard_log" => Some(Mode::OnboardLog),
            "host_poll" => Some(Mode::HostPoll),
            _ => None,
        }
    }
}

/// What a condition does when it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Ends the capture.
    Stop,
    /// Adds a time mark and carries on.
    Mark,
}

/// One `stop_when` or `mark_when` condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cond {
    /// What it does.
    pub role: Role,
    /// The watched source, one of the capture's own.
    pub source: String,
    /// `lt`, `le`, `gt` or `ge`.
    pub cmp: Cmp,
    /// The threshold, a design decimal.
    pub value: String,
    /// The longest the bench may take to act, in milliseconds.
    pub within_ms: u64,
    /// How long it must hold, in milliseconds.
    pub hold_ms: u64,
}

/// A parsed `capture.start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// The capturing instrument.
    pub target: String,
    /// Where the samples come from.
    pub mode: Mode,
    /// The recorded sources, in the order given.
    pub sources: Vec<String>,
    /// Readings per second.
    pub rate: u32,
    /// Planned length in seconds.
    pub duration_s: u64,
    /// `stop_when` conditions first, then `mark_when`, each in the order
    /// given. A mark's name uses its index in this list.
    pub conds: Vec<Cond>,
}

/// What [`parse`] needs to know about the bench. The caller answers from the
/// instrument inventory (a driver's manifest and the configuration), so this
/// module names no reader and no driver.
pub trait Catalog {
    /// Whether `source` is a bench-owned, numeric source of instrument
    /// `target`. A source on a listen-only port, or a text channel, is not.
    fn owns_numeric(&self, target: &str, source: &str) -> bool;
    /// The source's period in milliseconds, if the source exists.
    fn period_ms(&self, source: &str) -> Option<u64>;
    /// The least `within_ms` the source allows: its period plus the
    /// latency from the instrument to the daemon.
    fn min_within_ms(&self, source: &str) -> Option<u64>;
    /// The fastest rate `target` can capture in `mode`, readings per second.
    fn max_rate(&self, target: &str, mode: Mode) -> Option<u32>;
}

fn instrument_id_shaped(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.contains('/')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn source_shaped(s: &str) -> bool {
    s.len() <= 80
        && s.split_once('/').is_some_and(|(i, c)| {
            instrument_id_shaped(i)
                && !c.is_empty()
                && c.len() <= 47
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
        })
}

const TAKES: &str = "capture.start takes target, mode, source (one id or a list), rate, duration, stop_when and mark_when (at most 4 conditions together), and no other field; a condition takes source, cmp (lt, le, gt, ge), value, within_ms and hold_ms";

fn invalid() -> Refusal {
    refuse("invalid_arguments", TAKES)
}

fn parse_cond(
    role: Role,
    v: &Value,
    spec_sources: &[String],
    cat: &dyn Catalog,
) -> Result<Cond, Refusal> {
    let m = v.as_object().ok_or_else(invalid)?;
    if m.keys().any(|k| {
        !matches!(
            k.as_str(),
            "source" | "cmp" | "value" | "within_ms" | "hold_ms"
        )
    }) {
        return Err(invalid());
    }
    let source = match m.get("source") {
        Some(Value::String(s)) if source_shaped(s) => s.clone(),
        _ => return Err(invalid()),
    };
    // A condition watches a source the capture records: it judges what the
    // job keeps, and a source outside the job could not be shown with it.
    if !spec_sources.contains(&source) {
        return Err(refuse(
            "unknown_source",
            "a condition's source must be one of the sources the capture records",
        ));
    }
    let cmp = match m.get("cmp").and_then(Value::as_str) {
        Some("lt") => Cmp::Lt,
        Some("le") => Cmp::Le,
        Some("gt") => Cmp::Gt,
        Some("ge") => Cmp::Ge,
        Some(_) => {
            return Err(refuse(
                "not_in_vocabulary",
                "cmp is one of lt, le, gt, ge for a capture condition",
            ))
        }
        None => return Err(invalid()),
    };
    let value = match m.get("value") {
        Some(Value::String(s)) if is_design_decimal(s) => s.clone(),
        Some(Value::String(_)) => {
            return Err(refuse(
                "bad_decimal",
                "value is a decimal string such as \"0.500\"",
            ))
        }
        _ => return Err(invalid()),
    };
    let within_ms = m
        .get("within_ms")
        .and_then(Value::as_u64)
        .ok_or_else(invalid)?;
    if within_ms > MAX_WITHIN_MS {
        return Err(refuse("limit_out_of_range", "within_ms is at most 60000"));
    }
    let least = cat
        .min_within_ms(&source)
        .ok_or_else(|| refuse("unknown_source", "no such source"))?;
    if within_ms < least {
        return Err(refuse(
            "within_too_short",
            "within_ms is below the source's period plus its latency, so the bench could not act in time",
        ));
    }
    let hold_ms = match m.get("hold_ms") {
        None => 0,
        Some(v) => v.as_u64().ok_or_else(invalid)?,
    };
    if hold_ms > MAX_HOLD_MS {
        return Err(refuse("limit_out_of_range", "hold_ms is at most 60000"));
    }
    Ok(Cond {
        role,
        source,
        cmp,
        value,
        within_ms,
        hold_ms,
    })
}

fn conds_of(
    m: &Map<String, Value>,
    key: &str,
    role: Role,
    spec_sources: &[String],
    cat: &dyn Catalog,
) -> Result<Vec<Cond>, Refusal> {
    match m.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => {
            if a.len() > MAX_CONDITIONS {
                return Err(refuse(
                    "too_many_conditions",
                    "at most 4 stop_when and mark_when conditions together",
                ));
            }
            a.iter()
                .map(|v| parse_cond(role, v, spec_sources, cat))
                .collect()
        }
        Some(_) => Err(invalid()),
    }
}

/// Reads the arguments of `capture.start` against the bench.
///
/// # Errors
///
/// A [`Refusal`] naming the fault, before any effect.
pub fn parse(arguments: &Value, cat: &dyn Catalog) -> Result<Spec, Refusal> {
    let m = arguments.as_object().ok_or_else(invalid)?;
    if m.keys().any(|k| {
        !matches!(
            k.as_str(),
            "target" | "mode" | "source" | "rate" | "duration" | "stop_when" | "mark_when"
        )
    }) {
        return Err(invalid());
    }
    let target = match m.get("target") {
        Some(Value::String(s)) if instrument_id_shaped(s) => s.clone(),
        _ => return Err(invalid()),
    };
    let mode = match m.get("mode").and_then(Value::as_str) {
        Some(s) => Mode::parse(s)
            .ok_or_else(|| refuse("not_in_vocabulary", "mode is onboard_log or host_poll"))?,
        None => return Err(invalid()),
    };
    let sources: Vec<String> = match m.get("source") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) if !a.is_empty() && a.len() <= MAX_SOURCES => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(invalid))
            .collect::<Result<_, _>>()?,
        _ => return Err(invalid()),
    };
    for (i, s) in sources.iter().enumerate() {
        if !source_shaped(s) || sources[..i].contains(s) {
            return Err(invalid());
        }
        if !cat.owns_numeric(&target, s) {
            return Err(refuse(
                "unknown_source",
                "a captured source must be a bench-owned numeric source of the target instrument",
            ));
        }
    }
    let rate = match m.get("rate").and_then(Value::as_u64) {
        Some(r) => u32::try_from(r).map_err(|_| {
            refuse(
                "rate_out_of_range",
                "rate is from 1 to the instrument's own limit",
            )
        })?,
        None => return Err(invalid()),
    };
    let max_rate = cat
        .max_rate(&target, mode)
        .ok_or_else(|| refuse("unknown_source", "no such instrument"))?;
    if rate < 1 || rate > max_rate {
        return Err(refuse(
            "rate_out_of_range",
            "rate is from 1 to the instrument's own limit",
        ));
    }
    let duration_s = match m.get("duration").and_then(Value::as_u64) {
        Some(d) if (1..=MAX_DURATION_S).contains(&d) => d,
        Some(_) => {
            return Err(refuse(
                "duration_out_of_range",
                "duration is from 1 to 28800 seconds",
            ))
        }
        None => return Err(invalid()),
    };
    let mut conds = conds_of(m, "stop_when", Role::Stop, &sources, cat)?;
    conds.extend(conds_of(m, "mark_when", Role::Mark, &sources, cat)?);
    if conds.len() > MAX_CONDITIONS {
        return Err(refuse(
            "too_many_conditions",
            "at most 4 stop_when and mark_when conditions together",
        ));
    }
    Ok(Spec {
        target,
        mode,
        sources,
        rate,
        duration_s,
        conds,
    })
}

// ---- running a job ---------------------------------------------------------

/// How a capture ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Reached its planned duration.
    Completed,
    /// A `stop_when` held.
    StopCondition,
    /// The caller stopped it (`capture.stop`).
    Stopped,
    /// The caller cancelled it (`job.cancel`).
    Cancelled,
    /// The meter's function changed at its front panel.
    ChangedAtPanel,
    /// The instrument was unplugged.
    InstrumentLost,
}

impl Ended {
    /// The closed word shown as `ended`.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Ended::Completed => "completed",
            Ended::StopCondition => "stop_condition",
            Ended::Stopped => "stopped",
            Ended::Cancelled => "cancelled",
            Ended::ChangedAtPanel => "changed_at_panel",
            Ended::InstrumentLost => "instrument_lost",
        }
    }
}

/// One sample pushed to a job. `value` is `None` for a stale or absent
/// sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// The source.
    pub source: String,
    /// When the host received it, nanoseconds since the epoch.
    pub at_ns: i64,
    /// The reading as the instrument wrote it, or `None` when stale or absent.
    pub value: Option<String>,
}

/// A time mark a `mark_when` added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// `c<i>.<n>`, from the closed grammar.
    pub name: String,
    /// The source that triggered it.
    pub source: String,
    /// The time of the reading that completed the hold.
    pub at_ns: i64,
    /// That reading's text.
    pub value: String,
}

/// The reading that ended a capture by a `stop_when`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopReading {
    /// The condition's index in [`Spec::conds`].
    pub cond: usize,
    /// The source.
    pub source: String,
    /// Its time.
    pub at_ns: i64,
    /// Its text.
    pub value: String,
}

/// What a sample did to a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A mark was added.
    Mark(Mark),
    /// A mark would have been added but the job holds [`MAX_MARKS`].
    MarksFull,
    /// The job ended on a `stop_when`.
    Stop(StopReading),
}

#[derive(Debug, Clone, Default)]
struct CondState {
    /// Receive time of the first sample of the current holding run.
    held_since: Option<i64>,
    /// A mark's hold completed and it has not stopped holding since.
    latched: bool,
    /// Times a mark fired.
    fired: u32,
}

/// The default statistics of one source (design section 11): decimal strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    /// Fresh samples kept.
    pub count: u64,
    /// The first.
    pub first: Option<String>,
    /// The latest.
    pub last: Option<String>,
    /// The smallest, by exact decimal comparison.
    pub min: Option<String>,
    /// The largest.
    pub max: Option<String>,
    /// Stale or absent samples seen.
    pub missed: u64,
    sum: Sum,
}

/// An exact running sum, `None` once a value cannot be held exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sum(Option<(i128, u32)>);

/// Most fractional digits the mean keeps.
const MAX_SCALE: u32 = 18;

fn scaled(text: &str) -> Option<(i128, u32)> {
    let (neg, rest) = text.strip_prefix('-').map_or((false, text), |r| (true, r));
    let (int, frac) = rest.split_once('.').unwrap_or((rest, ""));
    let scale = u32::try_from(frac.len()).ok()?;
    if scale > MAX_SCALE || int.len() + frac.len() > 30 {
        return None;
    }
    let n: i128 = format!("{int}{frac}").parse().ok()?;
    Some((if neg { -n } else { n }, scale))
}

impl Sum {
    fn add(&mut self, text: &str) {
        let Some((n, s)) = scaled(text) else {
            self.0 = None;
            return;
        };
        if let Some((acc, as_)) = self.0 {
            let target = as_.max(s);
            let up = |v: i128, from: u32| {
                10i128
                    .checked_pow(target - from)
                    .and_then(|p| v.checked_mul(p))
            };
            self.0 = match (up(acc, as_), up(n, s)) {
                (Some(a), Some(b)) => a.checked_add(b).map(|t| (t, target)),
                _ => None,
            };
        }
    }
}

impl Stats {
    fn new() -> Stats {
        Stats {
            count: 0,
            first: None,
            last: None,
            min: None,
            max: None,
            missed: 0,
            sum: Sum(Some((0, 0))),
        }
    }

    fn push(&mut self, value: &str) {
        self.count += 1;
        if self.first.is_none() {
            self.first = Some(value.to_owned());
        }
        self.last = Some(value.to_owned());
        let x = parse_dec(value);
        if self
            .min
            .as_deref()
            .is_none_or(|m| cmp_dec(&x, &parse_dec(m)) == Ordering::Less)
        {
            self.min = Some(value.to_owned());
        }
        if self
            .max
            .as_deref()
            .is_none_or(|m| cmp_dec(&x, &parse_dec(m)) == Ordering::Greater)
        {
            self.max = Some(value.to_owned());
        }
        self.sum.add(value);
    }

    /// The mean as a decimal string with up to 12 fractional digits, rounded
    /// half away from zero, or `None` when there is no sample or the sum
    /// could not be held exactly.
    #[must_use]
    pub fn mean(&self) -> Option<String> {
        const OUT: u32 = 12;
        let (sum, scale) = self.sum.0?;
        if self.count == 0 {
            return None;
        }
        let n = i128::from(self.count);
        // mean * 10^OUT = sum * 10^(OUT - scale) / n, in integers.
        let (num, den) = if scale <= OUT {
            (sum.checked_mul(10i128.checked_pow(OUT - scale)?)?, n)
        } else {
            (sum, n.checked_mul(10i128.checked_pow(scale - OUT)?)?)
        };
        let neg = num < 0;
        let a = num.unsigned_abs();
        let d = den.unsigned_abs();
        let q = a / d + u128::from((a % d) * 2 >= d);
        let (int, frac) = (q / 10u128.pow(OUT), q % 10u128.pow(OUT));
        let mut s = format!("{int}.{frac:012}");
        while s.ends_with('0') && !s.ends_with(".0") {
            s.pop();
        }
        if neg && q != 0 {
            s.insert(0, '-');
        }
        Some(s)
    }
}

/// A job's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Capturing.
    Running,
    /// Ended, how and when; and the reading, for a stop condition.
    Ended {
        /// How.
        how: Ended,
        /// When, nanoseconds since the epoch.
        at_ns: i64,
        /// The reading that caused a `stop_condition`.
        reading: Option<StopReading>,
    },
}

/// One capture.
#[derive(Debug, Clone)]
pub struct Job {
    /// The number of `job-N`.
    pub id: u64,
    /// The principal that started it.
    pub owner: String,
    /// What was asked.
    pub spec: Spec,
    /// When it started, nanoseconds since the epoch.
    pub started_ns: i64,
    /// The instrument's configuration version held for the job.
    pub config_version: u64,
    /// Running or ended.
    pub state: State,
    /// The marks added, oldest first.
    pub marks: Vec<Mark>,
    /// Marks left out because the job held [`MAX_MARKS`].
    pub marks_dropped: u64,
    stats: BTreeMap<String, Stats>,
    cond_state: Vec<CondState>,
}

impl Job {
    fn new(id: u64, owner: &str, spec: Spec, started_ns: i64, config_version: u64) -> Job {
        let stats = spec
            .sources
            .iter()
            .map(|s| (s.clone(), Stats::new()))
            .collect();
        let cond_state = vec![CondState::default(); spec.conds.len()];
        Job {
            id,
            owner: owner.to_owned(),
            spec,
            started_ns,
            config_version,
            state: State::Running,
            marks: Vec::new(),
            marks_dropped: 0,
            stats,
            cond_state,
        }
    }

    /// The handle, `job-N`.
    #[must_use]
    pub fn handle(&self) -> String {
        format!("job-{}", self.id)
    }

    /// Whether it is still capturing.
    #[must_use]
    pub fn running(&self) -> bool {
        self.state == State::Running
    }

    /// The statistics of one source.
    #[must_use]
    pub fn stats(&self, source: &str) -> Option<&Stats> {
        self.stats.get(source)
    }

    /// Takes one sample. A sample after the job ended, or for a source the
    /// job does not record, changes nothing: nothing after an end is mixed
    /// in. Returns what the sample did.
    pub fn observe(&mut self, sample: &Sample) -> Vec<Event> {
        let mut events = Vec::new();
        // A sample at or past the planned end is not mixed in: the job ends
        // first, whether or not the caller ran `tick`.
        self.tick(sample.at_ns);
        if !self.running() {
            return events;
        }
        let Some(stats) = self.stats.get_mut(&sample.source) else {
            return events;
        };
        // Text that is not a design decimal (meter overload text, garbage)
        // is no reading: it counts as a stale sample, never as a number.
        let value = sample.value.as_deref().filter(|v| is_design_decimal(v));
        match value {
            Some(v) => stats.push(v),
            None => stats.missed += 1,
        }
        for i in 0..self.spec.conds.len() {
            let c = &self.spec.conds[i];
            if c.source != sample.source {
                continue;
            }
            let holds = value.is_some_and(|v| holds(c, v));
            let st = &mut self.cond_state[i];
            if !holds {
                // A stale or absent sample lands here too: it restarts the
                // hold, and a mark re-arms.
                st.held_since = None;
                st.latched = false;
                continue;
            }
            let since = *st.held_since.get_or_insert(sample.at_ns);
            let held_ms =
                u64::try_from((sample.at_ns - since).max(0) / 1_000_000).unwrap_or(u64::MAX);
            if held_ms < c.hold_ms {
                continue;
            }
            let value = value.unwrap_or_default().to_owned();
            match c.role {
                Role::Stop => {
                    let reading = StopReading {
                        cond: i,
                        source: sample.source.clone(),
                        at_ns: sample.at_ns,
                        value,
                    };
                    events.push(Event::Stop(reading.clone()));
                    self.state = State::Ended {
                        how: Ended::StopCondition,
                        at_ns: sample.at_ns,
                        reading: Some(reading),
                    };
                    // The first stop that holds ends the job; later
                    // conditions judge nothing more.
                    return events;
                }
                Role::Mark => {
                    if st.latched {
                        continue;
                    }
                    st.latched = true;
                    st.fired += 1;
                    if self.marks.len() >= MAX_MARKS {
                        self.marks_dropped += 1;
                        events.push(Event::MarksFull);
                        continue;
                    }
                    let mark = Mark {
                        name: format!("c{i}.{}", st.fired),
                        source: sample.source.clone(),
                        at_ns: sample.at_ns,
                        value,
                    };
                    self.marks.push(mark.clone());
                    events.push(Event::Mark(mark));
                }
            }
        }
        events
    }

    /// Ends the job at `now_ns` if it has run its planned duration. Returns
    /// whether it ended now.
    pub fn tick(&mut self, now_ns: i64) -> bool {
        let planned = i64::try_from(self.spec.duration_s)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000_000_000);
        if self.running() && now_ns.saturating_sub(self.started_ns) >= planned {
            self.end(Ended::Completed, now_ns);
            return true;
        }
        false
    }

    /// Ends a running job. A job that already ended keeps its first end.
    pub fn end(&mut self, how: Ended, at_ns: i64) {
        if self.running() {
            self.state = State::Ended {
                how,
                at_ns,
                reading: None,
            };
        }
    }
}

fn holds(c: &Cond, reading: &str) -> bool {
    let o = cmp_dec(&parse_dec(reading), &parse_dec(&c.value));
    match c.cmp {
        Cmp::Lt => o == Ordering::Less,
        Cmp::Le => o != Ordering::Greater,
        Cmp::Gt => o == Ordering::Greater,
        Cmp::Ge => o != Ordering::Less,
        // `parse` admits no other word.
        Cmp::Between | Cmp::Outside => false,
    }
}

// ---- the job table -----------------------------------------------------------

/// Why a start was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The instrument is already capturing: the job and its owner.
    AlreadyCapturing {
        /// The running job's number.
        job: u64,
        /// Its principal.
        owner: String,
    },
    /// The table holds [`MAX_JOBS`] running jobs.
    TooManyJobs,
    /// The allocator handed out a number the store already holds.
    NumberInUse,
}

/// Why a stop or cancel was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActError {
    /// No such job, or its record was dropped.
    Unknown,
    /// The job belongs to another principal. Own jobs only.
    NotYours,
    /// The job has already ended.
    NotRunning,
}

/// The daemon's jobs. A job's number comes from the bench-wide `job-N`
/// allocator (shared with `operator.request`), which never reuses one; the
/// store only refuses a number it already holds.
#[derive(Debug, Default)]
pub struct JobStore {
    jobs: BTreeMap<u64, Job>,
}

/// The number of a `job-N` handle, `None` for any other text.
#[must_use]
pub fn job_number(handle: &str) -> Option<u64> {
    let n = handle.strip_prefix("job-")?;
    if n.is_empty() || n.starts_with('0') || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse().ok()
}

impl JobStore {
    /// The running capture on `instrument`, if any.
    #[must_use]
    pub fn running_on(&self, instrument: &str) -> Option<&Job> {
        self.jobs
            .values()
            .find(|j| j.running() && j.spec.target == instrument)
    }

    /// The job `job-N`.
    #[must_use]
    pub fn get(&self, handle: &str) -> Option<&Job> {
        self.jobs.get(&job_number(handle)?)
    }

    /// Every job, oldest first.
    pub fn all(&self) -> impl Iterator<Item = &Job> {
        self.jobs.values()
    }

    /// Starts job number `id`, minted by the caller from the shared
    /// allocator. A start never overwrites: an instrument that is already
    /// capturing is refused, and so is a number the store holds.
    ///
    /// # Errors
    ///
    /// [`StartError`].
    pub fn start(
        &mut self,
        id: u64,
        owner: &str,
        spec: Spec,
        now_ns: i64,
        config_version: u64,
    ) -> Result<(), StartError> {
        if self.jobs.contains_key(&id) {
            return Err(StartError::NumberInUse);
        }
        if let Some(j) = self.running_on(&spec.target) {
            return Err(StartError::AlreadyCapturing {
                job: j.id,
                owner: j.owner.clone(),
            });
        }
        if self.jobs.values().filter(|j| j.running()).count() >= MAX_JOBS {
            return Err(StartError::TooManyJobs);
        }
        while self.jobs.len() >= MAX_JOBS {
            let Some(oldest) = self.jobs.values().find(|j| !j.running()).map(|j| j.id) else {
                break;
            };
            self.jobs.remove(&oldest);
        }
        self.jobs
            .insert(id, Job::new(id, owner, spec, now_ns, config_version));
        Ok(())
    }

    /// Ends the caller's own running job, as `capture.stop` (`Stopped`) or
    /// `job.cancel` (`Cancelled`).
    ///
    /// # Errors
    ///
    /// [`ActError`].
    pub fn act(
        &mut self,
        handle: &str,
        principal: &str,
        how: Ended,
        now_ns: i64,
    ) -> Result<(), ActError> {
        let job = job_number(handle)
            .and_then(|n| self.jobs.get_mut(&n))
            .ok_or(ActError::Unknown)?;
        if job.owner != principal {
            return Err(ActError::NotYours);
        }
        if !job.running() {
            return Err(ActError::NotRunning);
        }
        job.end(how, now_ns);
        Ok(())
    }

    /// Pushes a sample to every running job on `instrument`, returning each
    /// job's events.
    pub fn observe(&mut self, instrument: &str, sample: &Sample) -> Vec<(u64, Vec<Event>)> {
        self.jobs
            .values_mut()
            .filter(|j| j.running() && j.spec.target == instrument)
            .map(|j| (j.id, j.observe(sample)))
            .filter(|(_, e)| !e.is_empty())
            .collect()
    }

    /// Ends every running job on `instrument` (`changed_at_panel` or
    /// `instrument_lost`).
    pub fn end_on(&mut self, instrument: &str, how: Ended, at_ns: i64) {
        for j in self.jobs.values_mut() {
            if j.spec.target == instrument {
                j.end(how, at_ns);
            }
        }
    }

    /// Ends every running job that has run its planned duration.
    pub fn tick(&mut self, now_ns: i64) -> Vec<u64> {
        self.jobs
            .values_mut()
            .filter_map(|j| j.tick(now_ns).then_some(j.id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Cat;
    impl Catalog for Cat {
        fn owns_numeric(&self, target: &str, source: &str) -> bool {
            source.starts_with(&format!("{target}/")) && !source.ends_with("/text")
        }
        fn period_ms(&self, _: &str) -> Option<u64> {
            Some(100)
        }
        fn min_within_ms(&self, _: &str) -> Option<u64> {
            Some(150)
        }
        fn max_rate(&self, _: &str, mode: Mode) -> Option<u32> {
            Some(match mode {
                Mode::OnboardLog => 65,
                Mode::HostPoll => 10,
            })
        }
    }

    fn args() -> Value {
        json!({
            "target": "pwr1", "mode": "host_poll", "source": "pwr1/ibus",
            "rate": 5, "duration": 600,
            "stop_when": [{"source": "pwr1/ibus", "cmp": "gt", "value": "2.000",
                           "within_ms": 500, "hold_ms": 200}],
            "mark_when": [{"source": "pwr1/ibus", "cmp": "lt", "value": "0.100",
                           "within_ms": 500}]
        })
    }

    fn code(v: Value) -> &'static str {
        parse(&v, &Cat).unwrap_err().code
    }

    fn with(key: &str, v: Value) -> Value {
        let mut a = args();
        a[key] = v;
        a
    }

    fn s(at_ms: i64, v: Option<&str>) -> Sample {
        Sample {
            source: "pwr1/ibus".into(),
            at_ns: at_ms * 1_000_000,
            value: v.map(str::to_owned),
        }
    }

    fn job() -> Job {
        Job::new(1, "mac-1", parse(&args(), &Cat).unwrap(), 0, 7)
    }

    #[test]
    fn a_good_start_parses_with_stops_before_marks() {
        let spec = parse(&args(), &Cat).unwrap();
        assert_eq!(spec.conds.len(), 2);
        assert_eq!(spec.conds[0].role, Role::Stop);
        assert_eq!(spec.conds[1].role, Role::Mark);
        assert_eq!(spec.conds[1].hold_ms, 0);
    }

    #[test]
    fn the_grammar_is_closed() {
        assert_eq!(code(with("mode", json!("stream"))), "not_in_vocabulary");
        assert_eq!(code(with("rate", json!(11))), "rate_out_of_range");
        assert_eq!(code(with("rate", json!(0))), "rate_out_of_range");
        assert_eq!(
            code(with("duration", json!(28_801))),
            "duration_out_of_range"
        );
        assert_eq!(code(with("source", json!("pwr1/text"))), "unknown_source");
        assert_eq!(code(with("source", json!("dmm1/volt"))), "unknown_source");
        assert_eq!(code(with("extra", json!(1))), "invalid_arguments");
        let mut bad = args();
        bad["stop_when"][0]["cmp"] = json!("between");
        assert_eq!(code(bad), "not_in_vocabulary");
        let mut bad = args();
        bad["stop_when"][0]["value"] = json!("2,5");
        assert_eq!(code(bad), "bad_decimal");
        let mut bad = args();
        bad["stop_when"][0]["within_ms"] = json!(149);
        assert_eq!(code(bad), "within_too_short");
        let mut bad = args();
        bad["stop_when"][0]["hold_ms"] = json!(60_001);
        assert_eq!(code(bad), "limit_out_of_range");
        let mut bad = args();
        bad["stop_when"][0]["name"] = json!("anything");
        assert_eq!(code(bad), "invalid_arguments");
        // A condition may watch only a source the capture records.
        let mut bad = args();
        bad["mark_when"][0]["source"] = json!("pwr1/vbus");
        assert_eq!(code(bad), "unknown_source");
    }

    #[test]
    fn at_most_four_conditions_stops_and_marks_together() {
        let c = json!({"source": "pwr1/ibus", "cmp": "gt", "value": "1", "within_ms": 500});
        let mut a = args();
        a["stop_when"] = json!([c, c, c]);
        a["mark_when"] = json!([c, c]);
        assert_eq!(code(a), "too_many_conditions");
        let mut a = args();
        a["stop_when"] = json!([c, c, c, c]);
        a["mark_when"] = json!([]);
        assert!(parse(&a, &Cat).is_ok());
    }

    #[test]
    fn a_stop_holds_for_hold_ms_on_fresh_samples_then_ends_the_job() {
        let mut j = job();
        assert!(j.observe(&s(0, Some("2.500"))).is_empty());
        assert!(j.observe(&s(100, Some("2.500"))).is_empty());
        let ev = j.observe(&s(200, Some("2.600")));
        assert!(matches!(&ev[..], [Event::Stop(r)] if r.value == "2.600" && r.cond == 0));
        let State::Ended { how, reading, .. } = &j.state else {
            panic!()
        };
        assert_eq!(*how, Ended::StopCondition);
        assert_eq!(reading.as_ref().unwrap().at_ns, 200_000_000);
        // Nothing after the end is mixed in.
        let n = j.stats("pwr1/ibus").unwrap().count;
        assert!(j.observe(&s(300, Some("9"))).is_empty());
        assert_eq!(j.stats("pwr1/ibus").unwrap().count, n);
    }

    #[test]
    fn a_stale_or_non_holding_sample_restarts_the_hold() {
        let mut j = job();
        j.observe(&s(0, Some("2.500")));
        j.observe(&s(100, None));
        j.observe(&s(200, Some("2.500")));
        j.observe(&s(300, Some("1.000")));
        assert!(j.observe(&s(350, Some("2.500"))).is_empty());
        assert!(j.running());
        assert!(!j.observe(&s(550, Some("2.500"))).is_empty());
        assert_eq!(j.stats("pwr1/ibus").unwrap().missed, 1);
    }

    #[test]
    fn a_mark_fires_once_per_rising_edge_with_a_closed_name() {
        let mut j = job();
        let m = |j: &mut Job, t, v| j.observe(&s(t, Some(v)));
        let first = m(&mut j, 0, "0.050");
        assert!(matches!(&first[..], [Event::Mark(k)] if k.name == "c1.1"));
        assert!(m(&mut j, 100, "0.040").is_empty());
        assert!(m(&mut j, 200, "0.500").is_empty());
        let second = m(&mut j, 300, "0.050");
        assert!(matches!(&second[..], [Event::Mark(k)] if k.name == "c1.2"));
        assert_eq!(j.marks.len(), 2);
        assert!(j.running());
    }

    #[test]
    fn marks_are_bounded_and_the_overflow_is_counted() {
        let mut j = job();
        for n in 0..(MAX_MARKS as i64 + 3) {
            j.observe(&s(n * 200, Some("0.050")));
            j.observe(&s(n * 200 + 100, Some("0.500")));
        }
        assert_eq!(j.marks.len(), MAX_MARKS);
        assert_eq!(j.marks_dropped, 3);
    }

    #[test]
    fn text_that_is_not_a_decimal_is_a_missed_sample_not_a_number() {
        let mut j = job();
        for (t, v) in [(0, "OL"), (100, "1-2"), (200, "Inf"), (300, "")] {
            assert!(j.observe(&s(t, Some(v))).is_empty());
        }
        let st = j.stats("pwr1/ibus").unwrap();
        assert_eq!((st.count, st.missed), (0, 4));
        assert!(j.running());
    }

    #[test]
    fn a_sample_past_the_planned_end_is_not_mixed_in() {
        let mut j = job();
        assert!(j.observe(&s(700_000, Some("9"))).is_empty());
        let State::Ended { how, .. } = j.state else {
            panic!()
        };
        assert_eq!(how, Ended::Completed);
        assert_eq!(j.stats("pwr1/ibus").unwrap().count, 0);
    }

    #[test]
    fn comparison_is_exact_decimal_not_float() {
        let c = |cmp, value: &str| Cond {
            role: Role::Stop,
            source: "x/y".into(),
            cmp,
            value: value.into(),
            within_ms: 0,
            hold_ms: 0,
        };
        assert!(holds(
            &c(Cmp::Gt, "0.1000000000000000055511151231257827"),
            "0.1000000000000000055511151231257828"
        ));
        assert!(holds(&c(Cmp::Le, "1.0"), "1.000"));
        assert!(!holds(&c(Cmp::Lt, "1.0"), "1.000"));
        assert!(holds(&c(Cmp::Ge, "-0.5"), "-0.500"));
    }

    #[test]
    fn statistics_are_exact_decimal_strings() {
        let mut st = Stats::new();
        for v in ["0.1", "0.2", "0.30"] {
            st.push(v);
        }
        assert_eq!(st.count, 3);
        assert_eq!(st.first.as_deref(), Some("0.1"));
        assert_eq!(st.last.as_deref(), Some("0.30"));
        assert_eq!(st.min.as_deref(), Some("0.1"));
        assert_eq!(st.max.as_deref(), Some("0.30"));
        assert_eq!(st.mean().as_deref(), Some("0.2"));
        let mut neg = Stats::new();
        neg.push("-1");
        neg.push("-2");
        assert_eq!(neg.mean().as_deref(), Some("-1.5"));
        assert_eq!(Stats::new().mean(), None);
    }

    #[test]
    fn a_job_ends_at_its_planned_duration_and_keeps_its_first_end() {
        let mut j = job();
        assert!(!j.tick(599 * 1_000_000_000));
        assert!(j.tick(600 * 1_000_000_000));
        j.end(Ended::InstrumentLost, 700 * 1_000_000_000);
        let State::Ended { how, .. } = j.state else {
            panic!()
        };
        assert_eq!(how, Ended::Completed);
    }

    #[test]
    fn one_capture_per_instrument_own_jobs_only_ids_never_reused() {
        let spec = || parse(&args(), &Cat).unwrap();
        let mut t = JobStore::default();
        assert_eq!(t.start(1, "mac-1", spec(), 0, 1), Ok(()));
        assert_eq!(
            t.start(1, "mac-2", spec(), 0, 1),
            Err(StartError::NumberInUse)
        );
        assert_eq!(
            t.start(2, "mac-2", spec(), 1, 1),
            Err(StartError::AlreadyCapturing {
                job: 1,
                owner: "mac-1".into()
            })
        );
        assert_eq!(
            t.act("job-1", "mac-2", Ended::Cancelled, 2),
            Err(ActError::NotYours)
        );
        assert_eq!(
            t.act("job-9", "mac-1", Ended::Cancelled, 2),
            Err(ActError::Unknown)
        );
        assert_eq!(
            t.act("job-01", "mac-1", Ended::Cancelled, 2),
            Err(ActError::Unknown)
        );
        assert_eq!(t.act("job-1", "mac-1", Ended::Stopped, 2), Ok(()));
        assert_eq!(
            t.act("job-1", "mac-1", Ended::Stopped, 3),
            Err(ActError::NotRunning)
        );
        assert_eq!(t.start(2, "mac-2", spec(), 4, 1), Ok(()));
        assert_eq!(t.get("job-1").unwrap().handle(), "job-1");
    }

    #[test]
    fn a_panel_change_or_a_lost_instrument_ends_every_job_on_it() {
        let mut t = JobStore::default();
        t.start(1, "mac-1", parse(&args(), &Cat).unwrap(), 0, 1)
            .unwrap();
        t.end_on("pwr1", Ended::ChangedAtPanel, 5);
        let State::Ended { how, .. } = t.get("job-1").unwrap().state else {
            panic!()
        };
        assert_eq!(how, Ended::ChangedAtPanel);
        assert!(t.running_on("pwr1").is_none());
    }

    #[test]
    fn the_table_routes_samples_to_running_jobs_on_the_instrument() {
        let mut t = JobStore::default();
        t.start(1, "mac-1", parse(&args(), &Cat).unwrap(), 0, 1)
            .unwrap();
        let out = t.observe("pwr1", &s(0, Some("0.050")));
        assert_eq!(out.len(), 1);
        assert!(t.observe("dmm1", &s(0, Some("0.050"))).is_empty());
    }

    #[test]
    fn job_handles_are_strict() {
        assert_eq!(job_number("job-7"), Some(7));
        for bad in [
            "job-", "job-0", "job-07", "job--1", "Job-1", "rd-1", "job-1 ", "job-1\n",
        ] {
            assert_eq!(job_number(bad), None, "{bad:?}");
        }
    }
}
