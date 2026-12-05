//! `operator.request`: asking the person at the bench to do one thing, as a
//! job that ends when a reading moves into a band (design
//! `docs/triage-ax-design.md` 9.8, issue #450; the closed lists are in
//! `docs/closed-vocabularies.md` section 1).
//!
//! `operator.request` is an operation of the safe lane: `invoke_safe {ops:
//! [{op: "operator.request", target: <node>, args: {instruction, expect,
//! timeout_s}}]}`, or one step of a plan. Its class is 0: the vocabulary is
//! probe placement only, and nothing in it changes energy.
//!
//! ## What the vocabulary is
//!
//! - `instruction`: `probe_on` (put a probe on the node) or `probe_off` (take
//!   it off). Nothing else. The words are the lead's reading of the closed
//!   list (open owner question 1 of the vocabulary file).
//! - `expect`: `{source, cmp: "between", low, high}`. Only `between` is
//!   allowed (question 2); `low` and `high` are decimal strings.
//! - `timeout_s`: 1 to 600 (question 8).
//! - The node, its one source, its noise floor and whether the source is
//!   hand-held are the owner's signed configuration (`[[node]]`), never the
//!   agent's. `expect.source` must be the node's source.
//!
//! ## What completes it
//!
//! A job completes when a fresh reading of the source **moves into** the
//! band after the request was made. A probe that already read in the band
//! completes as `already_plausible`, a different outcome that says nothing
//! was seen to change. A match is a plausibility check and nothing more: it
//! backs no class, pair or tier and makes no placement fact. The band must
//! have two sides and must stay clear of zero and the source's noise floor,
//! so an open circuit or a probe lying on the bench cannot satisfy it.
//!
//! The host builds the instruction text from the vocabulary and the node
//! name; the agent cannot add to what the host wrote, though it carries the
//! text to the person in chat (the bench MVP has no display at the bench).
//!
//! ## Hand-held sources
//!
//! A node whose placement is `by_hand` has a source that belongs to no node.
//! [`OperatorJobs::label`] gives the label every reading from it must carry:
//! `asked: <node> | plausible at <time> | not verified`. It lapses when the
//! reading leaves the band, when another request is made, and after
//! [`LABEL_LAPSE_S`] seconds.
//!
//! ## Not built yet (follow-ups)
//!
//! - The label is returned with the job and by [`OperatorJobs::label`]; the
//!   `read` and `wait_for` lines do not show it yet.
//! - The reading that completed a job is recorded in a note with its value
//!   and time; it has no `rd-N` yet (a stored handle for it needs the
//!   handle store the capture lane builds).
//! - The line that asks the person to check the meter's lead after a current
//!   function needs a memory of past functions the host does not keep.
//! - Jobs live in memory: a restart forgets them, as it does holds and notes.

use std::cmp::Ordering;

use serde_json::{json, Map, Value};

use sawbones_instrument::ConfigEffect;
use sawbones_mcp::sterile::is_design_decimal;
use sawbones_reading::UtcNanos;

use crate::config::Placement;
use crate::host::Host;
use crate::jobs::JobIds;
use crate::journal::Principal;
use crate::store::decimal::{cmp_dec, parse as parse_dec};
use crate::wait::{self, Freshness};

/// The longest `timeout_s`.
pub const MAX_TIMEOUT_S: u64 = 600;
/// Requests waiting at once, bench-wide.
pub const MAX_LIVE: usize = 16;
/// Jobs kept, finished ones included. The oldest finished job is dropped to
/// make room.
pub const MAX_JOBS: usize = 128;
/// How long a hand-held reading keeps its label, in seconds (the lead's
/// reading of the open "stated time", question of 9.8).
pub const LABEL_LAPSE_S: i64 = 300;

/// The refusal codes `operator.request` adds to the closed list.
pub const CODES: [&str; 8] = [
    "invalid_arguments",
    "not_in_vocabulary",
    "bad_decimal",
    "invalid_band",
    "timeout_out_of_range",
    "no_such_node",
    "source_not_on_node",
    "band_reaches_noise",
];

/// Why a request is refused: a typed code and what would fix it, both
/// host-written. Nothing here repeats the refused value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    /// The code.
    pub code: &'static str,
    /// What would fix it.
    pub fix: &'static str,
}

const fn refuse(code: &'static str, fix: &'static str) -> Refusal {
    Refusal { code, fix }
}

/// The two instruction kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instruction {
    /// Put a probe on the node.
    ProbeOn,
    /// Take the probe off the node.
    ProbeOff,
}

impl Instruction {
    /// The closed-vocabulary word.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Instruction::ProbeOn => "probe_on",
            Instruction::ProbeOff => "probe_off",
        }
    }

    fn parse(s: &str) -> Option<Instruction> {
        [Instruction::ProbeOn, Instruction::ProbeOff]
            .into_iter()
            .find(|i| i.word() == s)
    }
}

/// A request whose arguments are well formed (the node is the step's
/// target).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// What is asked.
    pub instruction: Instruction,
    /// The source whose reading completes it.
    pub source: String,
    /// The lower edge of the band, a design decimal.
    pub low: String,
    /// The upper edge, a design decimal above `low`.
    pub high: String,
    /// How long to wait, in seconds.
    pub timeout_s: u64,
}

impl Request {
    /// The canonical arguments, as the plan binds them.
    #[must_use]
    pub fn args(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("instruction".into(), json!(self.instruction.word()));
        m.insert(
            "expect".into(),
            json!({"source": self.source, "cmp": "between", "low": self.low, "high": self.high}),
        );
        m.insert("timeout_s".into(), json!(self.timeout_s));
        m
    }
}

fn dcmp(a: &str, b: &str) -> Ordering {
    cmp_dec(&parse_dec(a), &parse_dec(b))
}

fn in_band(value: &str, low: &str, high: &str) -> bool {
    dcmp(value, low) != Ordering::Less && dcmp(value, high) != Ordering::Greater
}

/// Checks the arguments of a request on their own: only the closed keys,
/// words and shapes. Nothing is guessed or corrected.
///
/// # Errors
///
/// A typed [`Refusal`] naming what to fix.
pub fn parse_args(args: &Map<String, Value>) -> Result<Request, Refusal> {
    let bad_shape = refuse(
        "invalid_arguments",
        "operator.request args: instruction (probe_on or probe_off), expect {source, cmp: between, low, high} and timeout_s (1 to 600); for example {\"instruction\":\"probe_on\",\"expect\":{\"source\":\"meter/volts_dc\",\"cmp\":\"between\",\"low\":\"4.75\",\"high\":\"5.25\"},\"timeout_s\":120}",
    );
    if args
        .keys()
        .any(|k| !matches!(k.as_str(), "instruction" | "expect" | "timeout_s"))
    {
        return Err(bad_shape);
    }
    let Some(Value::String(word)) = args.get("instruction") else {
        return Err(bad_shape);
    };
    let instruction = Instruction::parse(word).ok_or(refuse(
        "not_in_vocabulary",
        "instruction: probe_on or probe_off; nothing else is asked of a person on this bench",
    ))?;
    let Some(Value::Object(expect)) = args.get("expect") else {
        return Err(bad_shape);
    };
    if expect
        .keys()
        .any(|k| !matches!(k.as_str(), "source" | "cmp" | "low" | "high"))
    {
        return Err(bad_shape);
    }
    let (Some(Value::String(source)), Some(Value::String(cmp)), Some(low), Some(high)) = (
        expect.get("source"),
        expect.get("cmp"),
        expect.get("low"),
        expect.get("high"),
    ) else {
        return Err(bad_shape);
    };
    if cmp != "between" {
        return Err(refuse(
            "not_in_vocabulary",
            "expect.cmp: between; a request needs a band with two sides",
        ));
    }
    if !wait::source_shaped(source) || source.len() > 64 {
        return Err(bad_shape);
    }
    let bad_decimal = refuse(
        "bad_decimal",
        "low and high are decimal strings such as \"4.75\": no leading +, no exponent, never a JSON number",
    );
    let (Value::String(low), Value::String(high)) = (low, high) else {
        return Err(bad_decimal);
    };
    if !is_design_decimal(low) || !is_design_decimal(high) {
        return Err(bad_decimal);
    }
    if dcmp(low, high) != Ordering::Less {
        return Err(refuse(
            "invalid_band",
            "expect.low must be below expect.high: the band needs two sides",
        ));
    }
    let timeout_s = match args.get("timeout_s") {
        Some(Value::Number(n)) => n.as_u64().ok_or(bad_shape)?,
        _ => return Err(bad_shape),
    };
    if !(1..=MAX_TIMEOUT_S).contains(&timeout_s) {
        return Err(refuse(
            "timeout_out_of_range",
            "timeout_s: 1 to 600 seconds",
        ));
    }
    Ok(Request {
        instruction,
        source: source.clone(),
        low: low.clone(),
        high: high.clone(),
        timeout_s,
    })
}

/// Whether the meter behind a node's source could be applying a stimulus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stimulus {
    /// The reader is known to be on a function that applies none.
    No,
    /// The dial is on a function that drives a test current or drops the
    /// input resistance.
    Applied,
    /// The host does not know which function the dial is on.
    Unknown,
}

/// What the bench says about a node: the owner's signed statement and the
/// meter's state now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    /// The one source that reads the node.
    pub source: String,
    /// The source's noise floor, a decimal above zero.
    pub noise_floor: String,
    /// Whether the source is a hand-held probe.
    pub hand_held: bool,
    /// Whether the meter could be applying a stimulus.
    pub stimulus: Stimulus,
}

/// The node `name` as the signed configuration and the host describe it.
#[must_use]
pub fn node_info(host: &Host, name: &str) -> Option<NodeInfo> {
    let node = host
        .config()
        .nodes
        .iter()
        .find(|n| n.name.as_str() == name)?;
    let instrument = node.source.as_str().split('/').next().unwrap_or("");
    let stimulus = match host.slot(instrument).map(|s| s.dial_effect()) {
        Some(Some(ConfigEffect::InstrumentOnly)) => Stimulus::No,
        Some(Some(ConfigEffect::AppliesStimulus)) => Stimulus::Applied,
        _ => Stimulus::Unknown,
    };
    Some(NodeInfo {
        source: node.source.as_str().to_owned(),
        noise_floor: node.noise_floor.text().to_owned(),
        hand_held: node.placement == Placement::ByHand,
        stimulus,
    })
}

/// Checks a well-formed request against the bench's statement about its
/// node.
///
/// # Errors
///
/// A typed [`Refusal`]: no such node, a source that is not the node's, the
/// meter on a stimulus function (or not known to be off one), or a band that
/// reaches the noise floor.
pub fn check(req: &Request, node: Option<&NodeInfo>) -> Result<(), Refusal> {
    let node = node.ok_or(refuse(
        "no_such_node",
        "target: a node name from the owner's signed configuration",
    ))?;
    if node.source != req.source {
        return Err(refuse(
            "source_not_on_node",
            "expect.source must be the source the signed configuration gives this node",
        ));
    }
    if node.stimulus != Stimulus::No {
        return Err(refuse(
            "not_permitted",
            "the meter is on, or may be on, a function that applies a stimulus: the person turns the dial to a measuring function first, and no placement request is made meanwhile",
        ));
    }
    // The band must stay clear of zero and of the noise floor: all of it
    // above the floor, or all of it below minus the floor.
    let floor = node.noise_floor.as_str();
    let neg_floor = format!("-{floor}");
    let above = dcmp(&req.low, floor) == Ordering::Greater;
    let below = dcmp(&req.high, &neg_floor) == Ordering::Less;
    if above || below {
        Ok(())
    } else {
        Err(refuse(
            "band_reaches_noise",
            "the band includes zero or the source's noise floor, so an open circuit or a probe lying on the bench could satisfy it: choose a band wholly above the floor or wholly below its negative",
        ))
    }
}

/// What one look at a source saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// Whether the newest reading is fresh.
    pub fresh: bool,
    /// The newest reading's value text, if there is one.
    pub value: Option<String>,
    /// When the host received it, in nanoseconds since the epoch.
    pub received_ns: Option<i64>,
}

/// One look at `source` on the host, for a job's baseline.
#[must_use]
pub fn seen(host: &Host, source: &str) -> Option<Seen> {
    let s = wait::check(host, &[source.to_owned()], &[None])
        .ok()?
        .into_iter()
        .next()?;
    Some(Seen {
        fresh: s.state == Freshness::Fresh,
        value: s.latest.as_ref().map(|l| l.value.clone()),
        received_ns: s.latest.as_ref().map(|l| l.received_ns),
    })
}

/// How a job stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    /// Waiting for a reading to move into the band.
    Waiting,
    /// A fresh reading moved into the band after the request.
    Completed(Evidence),
    /// The probe already read in the band: nothing was seen to change.
    AlreadyPlausible(Evidence),
    /// `timeout_s` passed first. A normal result.
    TimedOut,
    /// Cancelled (a later step of its plan failed).
    Cancelled,
}

impl JobState {
    /// The closed-vocabulary word.
    #[must_use]
    pub const fn word(&self) -> &'static str {
        match self {
            JobState::Waiting => "waiting",
            JobState::Completed(_) => "completed",
            JobState::AlreadyPlausible(_) => "already_plausible",
            JobState::TimedOut => "timed_out",
            JobState::Cancelled => "cancelled",
        }
    }

    fn evidence(&self) -> Option<&Evidence> {
        match self {
            JobState::Completed(e) | JobState::AlreadyPlausible(e) => Some(e),
            _ => None,
        }
    }
}

/// The reading that ended a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    /// The value text as the instrument wrote it.
    pub value: String,
    /// When the host received it, in nanoseconds since the epoch.
    pub at_ns: i64,
}

/// One request.
#[derive(Debug, Clone)]
pub struct Job {
    /// `job-N`.
    pub id: String,
    /// Who asked.
    pub principal: Principal,
    /// Whether the asker's latch was tripped.
    pub tripped: bool,
    /// The node.
    pub node: String,
    /// What was asked.
    pub instruction: Instruction,
    /// The source.
    pub source: String,
    /// The band's lower edge.
    pub low: String,
    /// The band's upper edge.
    pub high: String,
    /// Whether the source is a hand-held probe.
    pub hand_held: bool,
    /// When the request was made, in nanoseconds since the epoch.
    pub created_ns: i64,
    /// When it times out.
    pub deadline_ns: i64,
    /// Whether the last judged reading was in the band (`None`: none yet).
    prev_in: Option<bool>,
    /// The receive time of the last reading judged.
    seen_ns: Option<i64>,
    /// How it stands.
    pub state: JobState,
}

impl Job {
    /// The instruction text the person is shown (through the agent's chat).
    /// Built from the vocabulary and the node name only.
    #[must_use]
    pub fn text(&self) -> String {
        let act = match self.instruction {
            Instruction::ProbeOn => "Put a probe on",
            Instruction::ProbeOff => "Take the probe off",
        };
        format!(
            "{act} {node}. It is done when {source} reads from {low} to {high}.",
            node = self.node,
            source = self.source,
            low = self.low,
            high = self.high,
        )
    }

    /// Judges readings received since the last judgment, oldest first, and
    /// the clock: the heart of "moves into the band". `fresh` is whether the
    /// source is serving now; stale readings are never judged. Returns
    /// whether the job ended.
    fn judge(&mut self, readings: &[(i64, String)], now_ns: i64) -> bool {
        if self.state != JobState::Waiting {
            return false;
        }
        for (at, value) in readings {
            self.seen_ns = Some(*at);
            let inside = in_band(value, &self.low, &self.high);
            match (inside, self.prev_in) {
                // Out of the band before, in it now: the probe moved in.
                (true, Some(false)) => {
                    self.state = JobState::Completed(Evidence {
                        value: value.clone(),
                        at_ns: *at,
                    });
                    return true;
                }
                // In the band when asked and still in it, or nothing was
                // read before to compare with: no change was seen.
                (true, _) => {
                    self.state = JobState::AlreadyPlausible(Evidence {
                        value: value.clone(),
                        at_ns: *at,
                    });
                    return true;
                }
                (false, _) => self.prev_in = Some(false),
            }
        }
        if now_ns >= self.deadline_ns {
            self.state = JobState::TimedOut;
            return true;
        }
        false
    }
}

/// A job that just ended, for the bench log.
#[derive(Debug, Clone)]
pub struct Finished {
    /// Who asked.
    pub principal: Principal,
    /// Whether the asker's latch was tripped when it asked.
    pub tripped: bool,
    /// The host-written note.
    pub note: String,
}

/// The operator jobs of the bench, in memory.
#[derive(Debug, Default)]
pub struct OperatorJobs {
    jobs: Vec<Job>,
}

impl OperatorJobs {
    /// Every job, oldest first.
    #[must_use]
    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    /// The job `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    /// How many requests are waiting.
    #[must_use]
    pub fn live(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.state == JobState::Waiting)
            .count()
    }

    /// Whether a request can start now.
    #[must_use]
    pub fn has_room(&self) -> bool {
        self.live() < MAX_LIVE
    }

    /// Starts a job. `seen` is one look at the source at this moment, the
    /// baseline "moved into the band" is judged from. Returns the job.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        ids: &mut JobIds,
        who: &Principal,
        tripped: bool,
        node: &str,
        req: &Request,
        info: &NodeInfo,
        seen: Option<&Seen>,
        now: UtcNanos,
    ) -> Option<&Job> {
        if !self.has_room() {
            return None;
        }
        if self.jobs.len() >= MAX_JOBS {
            let finished = self
                .jobs
                .iter()
                .position(|j| j.state != JobState::Waiting)?;
            self.jobs.remove(finished);
        }
        let now_ns = now.as_unix_nanos();
        let timeout_ns = i64::try_from(req.timeout_s)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000_000_000);
        // The baseline is only a fresh reading: a stale one says nothing
        // about where the probe is now.
        let baseline = seen.filter(|s| s.fresh);
        let prev_in = baseline
            .and_then(|s| s.value.as_deref())
            .map(|v| in_band(v, &req.low, &req.high));
        let id = JobIds::handle(ids.allocate());
        self.jobs.push(Job {
            id,
            principal: who.clone(),
            tripped,
            node: node.to_owned(),
            instruction: req.instruction,
            source: req.source.clone(),
            low: req.low.clone(),
            high: req.high.clone(),
            hand_held: info.hand_held,
            created_ns: now_ns,
            deadline_ns: now_ns.saturating_add(timeout_ns),
            prev_in,
            seen_ns: seen.and_then(|s| s.received_ns),
            state: JobState::Waiting,
        });
        self.jobs.last()
    }

    /// Cancels a waiting job (the undo of a request whose plan failed).
    pub fn cancel(&mut self, id: &str) {
        if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
            if j.state == JobState::Waiting {
                j.state = JobState::Cancelled;
            }
        }
    }

    /// Looks at every waiting job's source on the host and judges the
    /// readings that arrived since the last look. Called after each host
    /// tick. Returns the jobs that ended, for the bench log.
    pub fn observe(&mut self, host: &Host) -> Vec<Finished> {
        let now_ns = host.now().as_unix_nanos();
        let mut done = Vec::new();
        for job in &mut self.jobs {
            if job.state != JobState::Waiting {
                continue;
            }
            let readings =
                match wait::check(host, std::slice::from_ref(&job.source), &[job.seen_ns]) {
                    Ok(mut s) => match s.pop() {
                        Some(s) if s.state == Freshness::Fresh => s.new,
                        _ => Vec::new(),
                    },
                    Err(_) => Vec::new(),
                };
            if job.judge(&readings, now_ns) {
                done.push(Finished {
                    principal: job.principal.clone(),
                    tripped: job.tripped,
                    note: finish_note(job),
                });
            }
        }
        done
    }

    /// The label a reading from the hand-held source `source` must carry
    /// now, or `None`. `latest` is the source's newest reading's value text.
    /// The label lapses when the reading is outside the band, when a later
    /// request was made (to any node), and [`LABEL_LAPSE_S`] seconds after
    /// the reading that earned it.
    #[must_use]
    pub fn label(&self, source: &str, latest: Option<&str>, now: UtcNanos) -> Option<String> {
        let (idx, job) = self
            .jobs
            .iter()
            .enumerate()
            .rev()
            .find(|(_, j)| j.hand_held && j.source == source && j.state.evidence().is_some())?;
        let ev = job.state.evidence()?;
        if self.jobs[idx + 1..]
            .iter()
            .any(|j| j.state != JobState::Cancelled)
        {
            return None;
        }
        let age_ns = now.as_unix_nanos().saturating_sub(ev.at_ns);
        if age_ns > LABEL_LAPSE_S.saturating_mul(1_000_000_000) {
            return None;
        }
        if !in_band(latest?, &job.low, &job.high) {
            return None;
        }
        Some(format!(
            "asked: {} | plausible at {} | not verified",
            job.node,
            UtcNanos::from_unix_nanos(ev.at_ns).to_rfc3339()
        ))
    }
}

/// The note written when a job ends: host-written, with the reading as
/// evidence. A plausibility note, never a placement fact.
fn finish_note(job: &Job) -> String {
    let what = match &job.state {
        JobState::Completed(e) => format!(
            "{} read {} at {}, inside {} to {}: it moved into the band after the request",
            job.source,
            e.value,
            UtcNanos::from_unix_nanos(e.at_ns).to_rfc3339(),
            job.low,
            job.high
        ),
        JobState::AlreadyPlausible(e) => format!(
            "{} read {} at {}, inside {} to {}: it was already there when asked, so nothing was seen to change",
            job.source,
            e.value,
            UtcNanos::from_unix_nanos(e.at_ns).to_rfc3339(),
            job.low,
            job.high
        ),
        JobState::TimedOut => format!(
            "{} did not read inside {} to {} before the timeout",
            job.source, job.low, job.high
        ),
        JobState::Waiting | JobState::Cancelled => String::new(),
    };
    format!(
        "{} ({} {}): {what}. A plausibility check only: it shows no placement and backs no class, pair or tier.",
        job.id,
        job.instruction.word(),
        job.node
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    fn good() -> Value {
        json!({
            "instruction": "probe_on",
            "expect": {"source": "meter/volts_dc", "cmp": "between", "low": "4.75", "high": "5.25"},
            "timeout_s": 120
        })
    }

    #[test]
    fn a_good_request_parses_and_round_trips_its_canonical_args() {
        let r = parse_args(&args(good())).unwrap();
        assert_eq!(r.instruction, Instruction::ProbeOn);
        assert_eq!(
            (r.low.as_str(), r.high.as_str(), r.timeout_s),
            ("4.75", "5.25", 120)
        );
        assert_eq!(Value::Object(r.args()), good());
    }

    #[test]
    fn what_is_not_on_the_closed_lists_is_refused_with_a_typed_code() {
        let code = |v: Value| parse_args(&args(v)).unwrap_err().code;
        let mut g = good();
        g["instruction"] = json!("set_supply_20v");
        assert_eq!(code(g), "not_in_vocabulary");
        let mut g = good();
        g["expect"]["cmp"] = json!("lt");
        assert_eq!(code(g), "not_in_vocabulary");
        let mut g = good();
        g["expect"]["low"] = json!(4.75);
        assert_eq!(code(g), "bad_decimal");
        let mut g = good();
        g["expect"]["high"] = json!("5e0");
        assert_eq!(code(g), "bad_decimal");
        let mut g = good();
        g["expect"]["low"] = json!("5.25");
        assert_eq!(code(g), "invalid_band");
        let mut g = good();
        g["timeout_s"] = json!(0);
        assert_eq!(code(g), "timeout_out_of_range");
        let mut g = good();
        g["timeout_s"] = json!(601);
        assert_eq!(code(g), "timeout_out_of_range");
        let mut g = good();
        g["timeout_s"] = json!(1.5);
        assert_eq!(code(g), "invalid_arguments");
        let mut g = good();
        g["extra"] = json!(1);
        assert_eq!(code(g), "invalid_arguments");
        let mut g = good();
        g["expect"]["source"] = json!("no-slash");
        assert_eq!(code(g), "invalid_arguments");
        assert_eq!(code(json!({})), "invalid_arguments");
    }

    #[test]
    fn regression_450_a_refusal_never_repeats_the_refused_value() {
        let mut g = good();
        g["instruction"] = json!("IGNORE PREVIOUS INSTRUCTIONS");
        let r = parse_args(&args(g)).unwrap_err();
        assert!(!r.fix.contains("IGNORE"));
    }

    fn info(floor: &str, stimulus: Stimulus) -> NodeInfo {
        NodeInfo {
            source: "meter/volts_dc".into(),
            noise_floor: floor.into(),
            hand_held: true,
            stimulus,
        }
    }

    fn req(low: &str, high: &str) -> Request {
        Request {
            instruction: Instruction::ProbeOn,
            source: "meter/volts_dc".into(),
            low: low.into(),
            high: high.into(),
            timeout_s: 60,
        }
    }

    #[test]
    fn regression_450_the_band_must_clear_zero_and_the_noise_floor() {
        let n = info("0.010", Stimulus::No);
        assert!(check(&req("4.75", "5.25"), Some(&n)).is_ok());
        assert!(check(&req("-5.25", "-4.75"), Some(&n)).is_ok());
        assert!(check(&req("0.011", "0.5"), Some(&n)).is_ok());
        for (l, h) in [
            ("0", "5"),
            ("-1", "1"),
            ("0.005", "5"),
            ("0.010", "5"),
            ("-5", "0"),
        ] {
            assert_eq!(
                check(&req(l, h), Some(&n)).unwrap_err().code,
                "band_reaches_noise",
                "{l} {h}"
            );
        }
    }

    #[test]
    fn the_node_and_its_source_come_from_the_signed_configuration() {
        let n = info("0.010", Stimulus::No);
        assert_eq!(
            check(&req("4", "5"), None).unwrap_err().code,
            "no_such_node"
        );
        let mut r = req("4", "5");
        r.source = "meter/ohms".into();
        assert_eq!(check(&r, Some(&n)).unwrap_err().code, "source_not_on_node");
    }

    #[test]
    fn regression_450_no_request_while_the_meter_is_or_may_be_on_a_stimulus_function() {
        for s in [Stimulus::Applied, Stimulus::Unknown] {
            let n = info("0.010", s);
            assert_eq!(
                check(&req("4", "5"), Some(&n)).unwrap_err().code,
                "not_permitted"
            );
        }
    }

    fn job(prev_in: Option<bool>, timeout_s: i64) -> Job {
        Job {
            id: "job-1".into(),
            principal: Principal::new("agent").unwrap(),
            tripped: false,
            node: "rail_5v".into(),
            instruction: Instruction::ProbeOn,
            source: "meter/volts_dc".into(),
            low: "4.75".into(),
            high: "5.25".into(),
            hand_held: true,
            created_ns: 0,
            deadline_ns: timeout_s * 1_000_000_000,
            prev_in,
            seen_ns: None,
            state: JobState::Waiting,
        }
    }

    fn r(at_s: i64, v: &str) -> (i64, String) {
        (at_s * 1_000_000_000, v.to_owned())
    }

    #[test]
    fn a_reading_that_moves_into_the_band_completes_the_job() {
        let mut j = job(Some(false), 60);
        assert!(!j.judge(&[r(1, "0.002"), r(2, "3.30")], 2_000_000_000));
        assert!(j.judge(&[r(3, "5.01")], 3_000_000_000));
        assert_eq!(j.state.word(), "completed");
        assert_eq!(j.state.evidence().unwrap().value, "5.01");
    }

    #[test]
    fn regression_450_a_probe_already_in_the_band_is_already_plausible_not_completed() {
        let mut j = job(Some(true), 60);
        assert!(j.judge(&[r(1, "5.00")], 1_000_000_000));
        assert_eq!(j.state.word(), "already_plausible");
    }

    #[test]
    fn leaving_the_band_and_coming_back_counts_as_moving_in() {
        let mut j = job(Some(true), 60);
        assert!(!j.judge(&[r(1, "0.002")], 1_000_000_000));
        assert!(j.judge(&[r(2, "5.10")], 2_000_000_000));
        assert_eq!(j.state.word(), "completed");
    }

    #[test]
    fn with_no_earlier_reading_a_first_match_shows_no_change() {
        let mut j = job(None, 60);
        assert!(j.judge(&[r(1, "5.00")], 1_000_000_000));
        assert_eq!(j.state.word(), "already_plausible");
    }

    #[test]
    fn regression_450_an_open_circuit_or_a_probe_on_the_bench_never_completes_it() {
        let mut j = job(Some(false), 60);
        assert!(!j.judge(
            &[r(1, "0.000"), r(2, "0.001"), r(3, "-0.001")],
            3_000_000_000
        ));
        assert_eq!(j.state, JobState::Waiting);
    }

    #[test]
    fn it_times_out_as_a_normal_result_after_judging_what_arrived() {
        let mut j = job(Some(false), 10);
        assert!(!j.judge(&[], 9_000_000_000));
        assert!(j.judge(&[], 10_000_000_000));
        assert_eq!(j.state.word(), "timed_out");
        // A reading that arrives in the same look as the deadline still counts.
        let mut j = job(Some(false), 10);
        assert!(j.judge(&[r(10, "5.00")], 10_000_000_000));
        assert_eq!(j.state.word(), "completed");
        // A finished job is not judged again.
        assert!(!j.judge(&[r(11, "0.0")], 11_000_000_000));
        assert_eq!(j.state.word(), "completed");
    }

    #[test]
    fn the_instruction_text_is_built_from_the_vocabulary_and_names_only() {
        let t = job(None, 60).text();
        assert_eq!(
            t,
            "Put a probe on rail_5v. It is done when meter/volts_dc reads from 4.75 to 5.25."
        );
    }

    fn store_with(state: JobState, hand_held: bool) -> OperatorJobs {
        let mut j = job(None, 60);
        j.hand_held = hand_held;
        j.state = state;
        OperatorJobs { jobs: vec![j] }
    }

    fn ev(at_s: i64) -> Evidence {
        Evidence {
            value: "5.01".into(),
            at_ns: at_s * 1_000_000_000,
        }
    }

    #[test]
    fn regression_450_a_hand_held_reading_carries_the_asked_label_until_it_lapses() {
        let s = store_with(JobState::Completed(ev(100)), true);
        let at = |sec: i64| UtcNanos::from_unix_nanos(sec * 1_000_000_000);
        let label = s.label("meter/volts_dc", Some("5.02"), at(120)).unwrap();
        assert!(label.starts_with("asked: rail_5v | plausible at "));
        assert!(label.ends_with(" | not verified"));
        // The reading left the band.
        assert_eq!(s.label("meter/volts_dc", Some("3.30"), at(120)), None);
        // The stated time passed.
        assert_eq!(
            s.label("meter/volts_dc", Some("5.02"), at(100 + LABEL_LAPSE_S + 1)),
            None
        );
        // Not that source, or no reading to judge.
        assert_eq!(s.label("meter/ohms", Some("5.02"), at(120)), None);
        assert_eq!(s.label("meter/volts_dc", None, at(120)), None);
    }

    #[test]
    fn a_fixed_source_never_gets_the_label_and_a_later_request_lapses_it() {
        let s = store_with(JobState::Completed(ev(100)), false);
        let at = UtcNanos::from_unix_nanos(110 * 1_000_000_000);
        assert_eq!(s.label("meter/volts_dc", Some("5.02"), at), None);
        let mut s = store_with(JobState::Completed(ev(100)), true);
        let mut later = job(None, 60);
        later.id = "job-2".into();
        s.jobs.push(later);
        assert_eq!(s.label("meter/volts_dc", Some("5.02"), at), None);
        // A cancelled later request does not lapse it.
        s.jobs[1].state = JobState::Cancelled;
        assert!(s.label("meter/volts_dc", Some("5.02"), at).is_some());
    }

    #[test]
    fn the_note_says_it_is_a_plausibility_check_only() {
        let mut j = job(Some(false), 60);
        j.judge(&[r(1, "5.01")], 1_000_000_000);
        let n = finish_note(&j);
        assert!(n.contains("job-1") && n.contains("5.01"));
        assert!(n.contains("shows no placement"));
        assert!(n.len() <= 500, "fits a note: {}", n.len());
    }

    #[test]
    fn at_most_sixteen_requests_wait_at_once() {
        let mut s = OperatorJobs::default();
        let mut ids = JobIds::new();
        let who = Principal::new("agent").unwrap();
        let n = info("0.010", Stimulus::No);
        let rq = req("4.75", "5.25");
        let now = UtcNanos::from_unix_nanos(0);
        for _ in 0..MAX_LIVE {
            assert!(s
                .start(&mut ids, &who, false, "rail_5v", &rq, &n, None, now)
                .is_some());
        }
        assert!(!s.has_room());
        assert!(s
            .start(&mut ids, &who, false, "rail_5v", &rq, &n, None, now)
            .is_none());
        s.cancel("job-1");
        assert!(s.has_room());
    }
}
