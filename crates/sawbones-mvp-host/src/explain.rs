//! The `explain` tool's logic (T.R.I.A.G.E. design, sections 5, 7.4 and 8):
//! why, and where from.
//!
//! `explain {ref_id}` takes one of four things and returns the chain behind
//! it in host-written lines:
//!
//! - a handle `rd-N` in the caller's store: the instrument, each channel's
//!   source, quantity and unit, the clock the readings were stamped with, the
//!   content hash, the count per tier, the configured pairs that touch it and
//!   the configuration entry the tier rests on;
//! - a source id (`instrument/channel`) or an instrument id: the same chain
//!   from the configuration and the host's state, without the stored part;
//! - a refusal code this host emits: which rule refused and what would have to
//!   be true for the call to pass ([`REFUSALS`], a table the host's authors
//!   write);
//! - a handle kind that arrives in phase B or later (`jr-`, `pl-`, ...):
//!   refused with `not_in_this_phase`. Anything else: `unknown_ref`.
//!
//! Every line is host-written and nothing a client sent is echoed back: an id
//! is printed only after it matched the configuration, the store or the
//! table. No identity string, descriptor string or plugin name is read here,
//! so the structured half is complete and built only from `Sterile` values.
//!
//! ## The latch (design section 8, today's coded rule)
//!
//! Lines that come only from the configuration or compiled tables (kinds,
//! configured pairs and tolerances, poll periods, the clock kind, refusal
//! rules) are host lines and do not report. A line whose content depends on
//! what a device reported (a pair's last verdict and check time, the check
//! counts, a stored set's tiers, quantities and units) goes through
//! `Envelope::claim` with [`Origin::Device`], and the structured half goes
//! through the same latch call, exactly as `read` and `crosscheck` do. A
//! result with no such line leaves the latch as it was. This stays so
//! through phases A to D.

use serde::Deserialize;
use serde_json::{json, Value};

use sawbones_mcp::sterile::Sterile;
use sawbones_mcp::store::{Handle, HandleKind, Store};
use sawbones_mcp::Envelope;
use sawbones_mcp::Latch as _;
use sawbones_reading::{Reading, Trust};
use sawbones_supervisor::Origin;

use crate::config::{InstrumentConfig, PairConfig};
use crate::host::{Host, PairStatus};
use crate::latch::HostLatch;
use crate::shape::VersionLedger;
use crate::shape::Vocab;
use crate::shape::EVIDENCE_TAG;
use crate::tools::{
    attach, count, dec_of, dec_text, evidence_line, evidence_of, failure, fixed_version, handle_of,
    instrument_content, live_version, n, name_of, obj, opt_time, output_schema, quantity_of,
    rounded_of, s_array, s_dec_or_null, s_evidence, s_id, s_object, s_quantity_or_null,
    s_source_or_null, s_time_or_null, s_uint, s_unit_or_null, s_version, s_word, source_of,
    stable_digest, tier_name, time_source_word, unit_of, unit_text, verdict_text, verdict_words,
    version_line, w, Snapshot, TIME_SOURCE_WORDS, TOOLS,
};

const TOOL: &str = "explain";

/// Handle prefixes whose kinds arrive in phase B or later (design section
/// 4). Refused with `not_in_this_phase`.
pub const LATER_PREFIXES: [&str; 9] = [
    "jr-", "pl-", "ap-", "job-", "sx-", "nt-", "hd-", "im-", "doc-",
];

/// The kind words of the configuration file, for the output schema.
const KIND_WORDS: [&str; 11] = [
    "xdm1241",
    "km003c",
    "sht45",
    "ds18b20",
    "dht22",
    "accel",
    "ld2410",
    "brain",
    "pinecil",
    "serial_tap",
    "netcheck",
];

/// Every status word of a pair's verdict.
const STATUS_WORDS: [&str; 5] = [
    "agree",
    "disagree",
    "not_comparable",
    "waiting",
    "not_checked",
];

/// Every reason word of a pair's verdict.
const REASON_WORDS: [&str; 9] = [
    "same_instrument",
    "unit_unknown",
    "unit_mismatch",
    "too_far_apart_in_time",
    "quantity_mismatch",
    "bad_tolerance",
    "stale",
    "waiting_side_a",
    "waiting_side_b",
];

/// A tool's words for the maximum tier counts, in the order of the tiers.
const TIER_KEYS: [&str; 5] = [
    "measured",
    "operator_attested",
    "documented",
    "agent_inferred",
    "unverified",
];

/// One refusal rule: what this host refuses with a code, and why.
#[derive(Debug, Clone, Copy)]
pub struct Refusal {
    /// The code, as `error.code` and in the text half.
    pub code: &'static str,
    /// The tools that refuse with it.
    pub tools: &'static [&'static str],
    /// The rule that refused, host-written.
    pub rule: &'static str,
    /// The rule as a closed word, for the structured half.
    pub rule_word: &'static str,
    /// What would have to be true for the call to pass, host-written.
    pub passes_when: &'static str,
    /// The same as a closed word.
    pub needs_word: &'static str,
}

/// Every refusal code this host emits, from `failure(` and `error_coded(`
/// in `src/` (`tests/explain.rs` checks that none is missing). Host-written
/// text; nothing here comes from a device, a file or a client.
pub const REFUSALS: [Refusal; 31] = [
    Refusal {
        code: "invalid_arguments",
        tools: &[
            "orient",
            "read",
            "crosscheck",
            "energy",
            "joints",
            "session_query",
            "explain",
            "render",
            "wait_for",
            "plan",
        ],
        rule: "the arguments did not fit the tool's input schema: a missing or unknown field, a value of the wrong type, or a combination the tool does not take (from and to without a handle, a handle named twice, a chart kind outside the three, a response_format outside the two)",
        rule_word: "arguments_outside_schema",
        passes_when: "send exactly the fields the tool's inputSchema lists, each with a value of the stated type, and for a tool that takes no arguments send none",
        needs_word: "arguments_fit_schema",
    },
    Refusal {
        code: "unknown_instrument",
        tools: &["read"],
        rule: "no instrument in the operator's configuration has that id",
        rule_word: "instrument_not_configured",
        passes_when: "name an instrument id that inventory lists",
        needs_word: "instrument_is_configured",
    },
    Refusal {
        code: "store_full",
        tools: &["read"],
        rule: "the session store has used every handle it can make, and a read keeps one each time",
        rule_word: "session_store_exhausted",
        passes_when: "start a new session (restart saw-bench); a store that has room makes a handle for each read",
        needs_word: "session_store_has_room",
    },
    Refusal {
        code: "bad_handle",
        tools: &["session_query", "render", "explain", "plan"],
        rule: "the value is not a read handle, which is rd- and a number",
        rule_word: "not_a_read_handle",
        passes_when: "pass a handle exactly as read printed it, rd- and a number",
        needs_word: "value_is_read_handle",
    },
    Refusal {
        code: "no_such_handle",
        tools: &["session_query", "render", "explain", "plan"],
        rule: "this session's store holds no such handle; a handle belongs to the session that made it",
        rule_word: "handle_not_in_store",
        passes_when: "pass a handle that a read made in this session; session_query lists them",
        needs_word: "handle_is_in_store",
    },
    Refusal {
        code: "empty_window",
        tools: &["session_query", "render"],
        rule: "no channel of the handle has a reading in from..to",
        rule_word: "window_holds_no_reading",
        passes_when: "choose from below the number of readings kept and to above from, or leave both out",
        needs_word: "window_overlaps_readings",
    },
    Refusal {
        code: "kind_not_served",
        tools: &["render"],
        rule: "the chart kind is one the schema names but this build does not draw; only band is served",
        rule_word: "chart_kind_not_served",
        passes_when: "ask for kind band, or leave kind out",
        needs_word: "chart_kind_is_band",
    },
    Refusal {
        code: "too_many_series",
        tools: &["render"],
        rule: "more than 4 series (one per channel of each handle) have readings in the window",
        rule_word: "over_four_series",
        passes_when: "name fewer handles, or narrow the window, so at most 4 series have readings",
        needs_word: "at_most_four_series",
    },
    Refusal {
        code: "not_drawable",
        tools: &["render"],
        rule: "the values cannot be drawn on one axis: not finite, a range too wide, or a label the chart's glyph set cannot draw",
        rule_word: "values_not_drawable",
        passes_when: "choose a window whose values are finite and fit one axis",
        needs_word: "values_fit_one_axis",
    },
    Refusal {
        code: "chart_too_large",
        tools: &["render"],
        rule: "the picture would be over the chart's byte cap",
        rule_word: "picture_over_cap",
        passes_when: "ask for fewer series or a narrower window so the picture fits the cap",
        needs_word: "picture_within_cap",
    },
    Refusal {
        code: "bucket_budget_spent",
        tools: &["render"],
        rule: "the chart's bucketed values (one per bucket or bin of each series) would take a source past its budget of 512 a rolling hour for this principal (design 7.3)",
        rule_word: "bucket_budget_spent",
        passes_when: "wait for the refill time the refusal names, or ask for fewer series or a narrower window; session_query statistics are never budgeted, and look comes in phase D",
        needs_word: "bucket_budget_left",
    },
    Refusal {
        code: "bad_cursor",
        tools: &["orient"],
        rule: "the cursor is not one orient makes: c-, 8 hex characters, -, and a sequence number this run has issued",
        rule_word: "not_an_orient_cursor",
        passes_when: "pass a cursor exactly as an earlier orient printed it, or leave cursor out for the last 24 hours",
        needs_word: "cursor_from_orient",
    },
    Refusal {
        code: "not_in_this_phase",
        tools: &["explain", "wait_for"],
        rule: "the ref is a handle kind, or the wait condition is a kind (job, approval, person), that arrives in phase B or later (jr-, pl-, ap-, job-, sx-, nt-, hd-, im-, doc-); this build does not describe them (plan makes pl- ids and the journal makes jr- ids, but explain does not read them yet)",
        rule_word: "handle_kind_arrives_later",
        passes_when: "nothing in this build makes such a handle or condition yet; pass an rd- handle, a source id, an instrument id or a refusal code to explain, and a numeric condition on an instrument channel to wait_for",
        needs_word: "handle_kind_is_issued",
    },
    Refusal {
        code: "unknown_ref",
        tools: &["explain"],
        rule: "the ref is not a handle in this store, a source or instrument of the configuration, or a refusal code this host emits, or it is not written as an id",
        rule_word: "ref_not_known",
        passes_when: "pass an rd- handle from read, an instrument/channel source id or an instrument id from inventory, or a refusal code from an error",
        needs_word: "ref_is_known",
    },
    Refusal {
        code: "not_in_vocabulary",
        tools: &["plan"],
        rule: "the operation kind is not in the compiled vocabulary (note.add, timemark.add, hold.acquire, hold.release)",
        rule_word: "op_not_in_vocabulary",
        passes_when: "name one of the four kinds",
        needs_word: "op_is_in_vocabulary",
    },
    Refusal {
        code: "version_required",
        tools: &["plan"],
        rule: "the kind's conflict policy is reject_if_stale and the step sent no if_version",
        rule_word: "version_not_sent",
        passes_when: "read the target and send its version as if_version",
        needs_word: "version_is_sent",
    },
    Refusal {
        code: "version_conflict",
        tools: &["plan"],
        rule: "the if_version sent is not the target's current version",
        rule_word: "version_is_stale",
        passes_when: "read the target again, then plan again",
        needs_word: "version_is_current",
    },
    Refusal {
        code: "replan_after_clear",
        tools: &["plan"],
        rule: "the kind needs a clear latch and the caller's latch is tripped",
        rule_word: "latch_is_tripped",
        passes_when: "clear the latch, then plan again",
        needs_word: "latch_is_clear",
    },
    Refusal {
        code: "outcome_unknown",
        tools: &["plan"],
        rule: "the journal holds an intent of unknown outcome on the target; it is never reported as failed and never retried",
        rule_word: "earlier_outcome_unknown",
        passes_when: "settle the earlier change on that target first, then plan again",
        needs_word: "earlier_outcome_settled",
    },
    Refusal {
        code: "irreversible_not_last",
        tools: &["plan"],
        rule: "the list has more than one step that cannot be taken back, or one that is not last",
        rule_word: "irreversible_step_misplaced",
        passes_when: "put the one step that cannot be taken back last, in a plan of its own if there are two",
        needs_word: "irreversible_step_is_last",
    },
    Refusal {
        code: "guarantee_unavailable",
        tools: &["plan"],
        rule: "the floor asked for is stronger than the bench can meet for this list (compensated is not built); the refusal names the strongest it can",
        rule_word: "guarantee_floor_too_high",
        passes_when: "ask for the strongest guarantee the refusal names, or a weaker floor, or split the list",
        needs_word: "guarantee_floor_is_met",
    },
    Refusal {
        code: "held",
        tools: &["plan"],
        rule: "the instrument is held by another principal",
        rule_word: "instrument_held_by_other",
        passes_when: "wait for the other hold to be released",
        needs_word: "instrument_is_not_held",
    },
    Refusal {
        code: "no_such_instrument",
        tools: &["plan"],
        rule: "the target of a hold is not an enrolled instrument",
        rule_word: "instrument_not_enrolled",
        passes_when: "target an instrument id that inventory lists",
        needs_word: "instrument_is_enrolled",
    },
    Refusal {
        code: "no_such_hold",
        tools: &["plan"],
        rule: "the target is not a live hold of the caller's; another principal's hold reads as none, so ids cannot be probed",
        rule_word: "hold_absent_or_not_yours",
        passes_when: "target a hold id of your own",
        needs_word: "hold_is_yours",
    },
    Refusal {
        code: "conflicting_steps",
        tools: &["plan"],
        rule: "two hold steps in one plan act on the same instrument, and each step is judged against the bench as it is now",
        rule_word: "two_hold_steps_one_instrument",
        passes_when: "plan one hold step per instrument, and the next after it commits",
        needs_word: "one_hold_step_per_instrument",
    },
    Refusal {
        code: "too_many_plans",
        tools: &["plan"],
        rule: "the caller already holds 32 live plans, the daemon already holds 256, or this run of the daemon has made a million",
        rule_word: "too_many_live_plans",
        passes_when: "commit the earlier plans or let them expire (600 s); a principal holds 32 live plans, the daemon 256, and after a million plans it needs a restart",
        needs_word: "plan_slot_is_free",
    },
    Refusal {
        code: "journal_unavailable",
        tools: &["session_query", "plan"],
        rule: "the bench keeps no intent journal in this mode, or the daemon could not open it at start (plan is refused only in the second case: it cannot see unsettled intents)",
        rule_word: "journal_not_open",
        passes_when: "ask a daemon whose journal opened; its log says why one did not",
        needs_word: "journal_is_open",
    },
    Refusal {
        code: "timeout_out_of_range",
        tools: &["wait_for"],
        rule: "timeout_s is outside 1 to 110 seconds; 110 is this design's cap, set under the two minutes after which a client may move a call to the background",
        rule_word: "timeout_outside_cap",
        passes_when: "pass timeout_s from 1 to 110, or leave it out for 30; wait again after a timeout, which is a normal result",
        needs_word: "timeout_within_cap",
    },
    Refusal {
        code: "bad_decimal",
        tools: &["wait_for"],
        rule: "a value is not a decimal string in the design's grammar (no exponent, no leading plus, never a JSON number)",
        rule_word: "value_not_decimal_string",
        passes_when: "write each value as a string such as \"4.75\" or \"-0.5\"",
        needs_word: "value_is_decimal_string",
    },
    Refusal {
        code: "unknown_source",
        tools: &["wait_for"],
        rule: "the source is not a numeric channel of a configured instrument served by a driver compiled into this host (a serial tap's counters are not waited on)",
        rule_word: "source_not_waitable",
        passes_when: "name an instrument/channel source that read lists for an instrument other than a serial tap",
        needs_word: "source_is_waitable",
    },
    Refusal {
        code: "cursor_not_built",
        tools: &["wait_for"],
        rule: "a changed-since-cursor condition needs the cursor orient makes, which this build does not have yet (#413)",
        rule_word: "cursor_not_in_build",
        passes_when: "wait on a numeric condition for now; the cursor condition arrives with orient",
        needs_word: "cursor_is_built",
    },
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    ref_id: String,
    #[serde(default)]
    response_format: Option<String>,
}

/// A source id for the text half: printed only when both parts are in the
/// closed vocabularies, as `read` does.
fn source_text(vocab: &Vocab, s: &str) -> String {
    Sterile::joined(&vocab.names, &vocab.channels, s)
        .map_or("(a source outside the table)".to_owned(), |_| s.to_owned())
}

/// A quantity for the text half, when it is in the closed table.
fn quantity_text(vocab: &Vocab, q: &str) -> String {
    Sterile::member(&vocab.quantities, q).map_or("(outside the table)".to_owned(), |_| q.to_owned())
}

/// An id as the schema words it: ascii letters and digits and `_ . / -`.
fn is_id_form(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'/'))
}

fn unknown_ref() -> Envelope {
    failure(
        TOOL,
        "unknown_ref",
        "that ref is not a handle in this store, a source or instrument of the configuration, or a refusal code this host emits; explain rd-N, instrument/channel, an instrument id or a code such as no_such_handle",
    )
}

/// Which pairs a chain is about.
#[derive(Clone, Copy)]
enum Touch<'a> {
    /// Every pair with a side on this instrument.
    Instrument(&'a str),
    /// Every pair with this source on a side.
    Source(&'a str),
}

impl Touch<'_> {
    fn hits(self, p: &PairConfig) -> bool {
        match self {
            Touch::Instrument(i) => p.a.instrument() == i || p.b.instrument() == i,
            Touch::Source(s) => p.a.source.as_str() == s || p.b.source.as_str() == s,
        }
    }
}

/// Runs the tool. Reads the host, the caller's store and the vocabularies,
/// and touches the latch only through [`Envelope::claim`] and the structured
/// claim, for lines a device's report shapes.
pub fn run(
    host: &Host,
    latch: &mut HostLatch,
    store: &Store<Snapshot>,
    ledger: &dyn VersionLedger,
    vocab: &Vocab,
    arguments: Value,
) -> Envelope {
    let Ok(a) = serde_json::from_value::<Args>(arguments) else {
        return failure(
            TOOL,
            "invalid_arguments",
            "invalid arguments for explain: it takes ref_id (an rd-N handle, a source id, an instrument id or a refusal code) and response_format (concise or detailed, optional), and no other field",
        );
    };
    let detailed = match a.response_format.as_deref() {
        None | Some("concise") => false,
        Some("detailed") => true,
        Some(_) => {
            return failure(
                TOOL,
                "invalid_arguments",
                "response_format is concise or detailed",
            );
        }
    };
    let format_word = if detailed { "detailed" } else { "concise" };
    let r = a.ref_id.as_str();
    if !is_id_form(r) {
        return unknown_ref();
    }
    if LATER_PREFIXES.iter().any(|p| r.starts_with(p)) {
        return failure(
            TOOL,
            "not_in_this_phase",
            "that handle kind arrives in phase B or later; this build makes only rd- handles (from read)",
        );
    }
    if r.starts_with("rd-") {
        return explain_handle(host, latch, store, ledger, vocab, r, detailed);
    }
    if r.contains('/') {
        return explain_source(host, latch, ledger, vocab, r, format_word, detailed);
    }
    if let Some(cfg) = instrument(host, r) {
        return explain_instrument(host, latch, ledger, vocab, cfg, format_word, detailed);
    }
    if let Some(row) = REFUSALS.iter().find(|x| x.code == r) {
        return explain_refusal(row, ledger, vocab, format_word);
    }
    unknown_ref()
}

fn instrument<'a>(host: &'a Host, id: &str) -> Option<&'a InstrumentConfig> {
    host.config()
        .instruments
        .iter()
        .find(|i| i.id.as_str() == id)
}

// ---- refusal --------------------------------------------------------------

fn explain_refusal(
    row: &Refusal,
    ledger: &dyn VersionLedger,
    vocab: &Vocab,
    format_word: &'static str,
) -> Envelope {
    let mut env = Envelope::default();
    env.host(format!(
        "explain {}: a refusal this host emits, from {}",
        row.code,
        row.tools.join(", ")
    ));
    env.host(format!("rule: {}", row.rule));
    env.host(format!("to pass: {}", row.passes_when));
    // The table is compiled in: its version is fixed by its own content.
    let digest = stable_digest(&json!({
        "code": row.code,
        "rule": row.rule,
        "passes_when": row.passes_when,
    }));
    let (token, version) = fixed_version(ledger, vocab, "explain", &digest, true);
    env.host(version_line(&token, "explain", true));
    env.structured_host(obj(vec![
        ("version", version),
        (
            "ref",
            obj(vec![("kind", w("refusal")), ("id", w(row.code))]),
        ),
        ("response_format", w(format_word)),
        (
            "refusal",
            obj(vec![
                ("code", w(row.code)),
                (
                    "tools",
                    Sterile::list(row.tools.iter().map(|t| w(t)).collect()),
                ),
                ("rule", w(row.rule_word)),
                ("needs", w(row.needs_word)),
            ]),
        ),
    ]));
    env
}

/// The version of an instrument's chain: the same token `read` gives for
/// `instrument/<id>` (the ledger is only looked up, never advanced).
fn instrument_version(
    host: &Host,
    ledger: &dyn VersionLedger,
    vocab: &Vocab,
    cfg: &InstrumentConfig,
) -> (String, String, Sterile) {
    let subject = format!("instrument/{}", cfg.id);
    let (token, version) = match host.slot(cfg.id.as_str()) {
        Some(slot) => live_version(
            ledger,
            vocab,
            &subject,
            &instrument_content(host, vocab, slot),
            true,
        ),
        None => fixed_version(
            ledger,
            vocab,
            &subject,
            &stable_digest(&json!({ "configured": cfg.id.as_str() })),
            true,
        ),
    };
    (token, subject, version)
}

// ---- chains ---------------------------------------------------------------

/// What every chain says about the instrument: configuration and compiled
/// tables only.
fn instrument_fields(host: &Host, vocab: &Vocab, cfg: &InstrumentConfig) -> Sterile {
    obj(vec![
        ("id", name_of(vocab, cfg.id.as_str())),
        ("kind", w(cfg.kind.as_str())),
        ("poll_ms", n(cfg.poll_ms)),
        ("clock", w(time_source_word(host.config().time_source))),
    ])
}

fn clock_line(host: &Host, what: &str) -> String {
    format!(
        "clock: {what} stamped by this host's clock, whose time source the operator states as {}",
        time_source_word(host.config().time_source)
    )
}

/// The configuration lines and the pairs that touch the subject. Returns the
/// pairs' typed form and whether a line reported to the latch.
fn config_and_pairs(
    host: &Host,
    latch: &mut HostLatch,
    vocab: &Vocab,
    env: &mut Envelope,
    cfg: &InstrumentConfig,
    touch: Touch<'_>,
    detailed: bool,
) -> (Vec<(&'static str, Sterile)>, bool) {
    let pairs: Vec<&PairStatus> = host
        .pairs()
        .iter()
        .filter(|p| touch.hits(p.config()))
        .collect();
    let names: Vec<String> = pairs
        .iter()
        .map(|p| p.config().name.as_str().to_owned())
        .collect();
    if pairs.is_empty() {
        env.host(format!(
            "configuration: instrument entry {} (kind {}, polled every {} ms); no configured pair names it, so none of its readings can earn the measured tier and the reader's own tier stands",
            cfg.id,
            cfg.kind.as_str(),
            cfg.poll_ms
        ));
    } else {
        env.host(format!(
            "configuration: instrument entry {} (kind {}, polled every {} ms); a reading earns the measured tier only through a configured pair that agrees while none of its pairs disagrees; pair entries naming it: {}",
            cfg.id,
            cfg.kind.as_str(),
            cfg.poll_ms,
            names.join(", ")
        ));
    }
    let mut claimed = false;
    let mut typed: Vec<Sterile> = Vec::new();
    for p in &pairs {
        let c = p.config();
        env.host(format!(
            "pair {}: a {} against b {}, tolerance {} ppm or {} absolute, skew up to {} ms, age up to {} ms",
            c.name,
            c.a.source,
            c.b.source,
            c.relative_ppm,
            dec_text(c.absolute.text()),
            c.max_skew_ms,
            c.max_age_ms,
        ));
        let (status, reason) = p
            .last()
            .map_or(("not_checked", None), |l| verdict_words(l.verdict));
        match p.last() {
            None => env.host(format!(
                "  last verdict of pair {}: not checked yet",
                c.name
            )),
            Some(last) => {
                claimed = true;
                env.claim(
                    latch,
                    Origin::Device,
                    format!(
                        "  last verdict of pair {}: {}",
                        c.name,
                        verdict_text(last.verdict)
                    ),
                );
            }
        }
        let mut fields: Vec<(&'static str, Sterile)> = vec![
            ("name", name_of(vocab, c.name.as_str())),
            (
                "a",
                obj(vec![("source", source_of(vocab, c.a.source.as_str()))]),
            ),
            (
                "b",
                obj(vec![("source", source_of(vocab, c.b.source.as_str()))]),
            ),
            (
                "tolerance",
                obj(vec![
                    ("relative_ppm", n(u64::from(c.relative_ppm))),
                    ("absolute", dec_of(c.absolute.text())),
                    (
                        "absolute_rounded",
                        Sterile::flag(rounded_of(c.absolute.text())),
                    ),
                ]),
            ),
            ("skew_ms", n(c.max_skew_ms)),
            ("age_ms", n(c.max_age_ms)),
            ("status", w(status)),
            ("reason", reason.map_or_else(Sterile::null, w)),
        ];
        if detailed {
            let (agree, disagree, other) = p.counts();
            claimed = true;
            env.claim(
                latch,
                Origin::Device,
                format!(
                    "  checks of pair {}: {agree} agree, {disagree} disagree, {other} not comparable; last check at {}",
                    c.name,
                    p.last()
                        .map_or("never".to_owned(), |l| l.at.to_rfc3339()),
                ),
            );
            fields.push((
                "checks",
                obj(vec![
                    ("agree", n(agree)),
                    ("disagree", n(disagree)),
                    ("not_comparable", n(other)),
                ]),
            ));
            fields.push(("last_check_at", opt_time(p.last().map(|l| l.at))));
        }
        typed.push(obj(fields));
    }
    let rests_on = obj(vec![
        ("instrument_entry", name_of(vocab, cfg.id.as_str())),
        (
            "pairs",
            Sterile::list(
                pairs
                    .iter()
                    .map(|p| name_of(vocab, p.config().name.as_str()))
                    .collect(),
            ),
        ),
        ("measured_possible", Sterile::flag(!pairs.is_empty())),
    ]);
    (
        vec![("rests_on", rests_on), ("pairs", Sterile::list(typed))],
        claimed,
    )
}

fn explain_source(
    host: &Host,
    latch: &mut HostLatch,
    ledger: &dyn VersionLedger,
    vocab: &Vocab,
    r: &str,
    format_word: &'static str,
    detailed: bool,
) -> Envelope {
    let Some((inst, _)) = r.split_once('/') else {
        return unknown_ref();
    };
    let Some(cfg) = instrument(host, inst) else {
        return unknown_ref();
    };
    // The source is known when the instrument has the channel or a pair names
    // it. The string printed is the host's own, not the caller's.
    let known: Option<String> = host
        .slot(inst)
        .and_then(|s| s.channels().keys().find(|k| k.as_str() == r).cloned())
        .or_else(|| {
            host.config()
                .pairs
                .iter()
                .flat_map(|p| [&p.a.source, &p.b.source])
                .find(|s| s.as_str() == r)
                .map(|s| s.as_str().to_owned())
        });
    // Which channels an instrument has reported is the device's doing (#415
    // review): once the slot has any, the answer (known, or refused as
    // unknown) depends on it and reports to the latch (design 8).
    let seen = host.slot(inst).is_some_and(|s| !s.channels().is_empty());
    let Some(source) = known else {
        if seen {
            latch.taint(Origin::Device);
        }
        return unknown_ref();
    };
    let mut env = Envelope::default();
    let head = format!(
        "explain {}: a source of instrument {} (kind {}, polled every {} ms)",
        source_text(vocab, &source),
        cfg.id,
        cfg.kind.as_str(),
        cfg.poll_ms
    );
    if seen {
        env.claim(latch, Origin::Device, head);
    } else {
        env.host(head);
    }
    env.host(clock_line(host, "its readings are"));
    let (tail, claimed) = config_and_pairs(
        host,
        latch,
        vocab,
        &mut env,
        cfg,
        Touch::Source(&source),
        detailed,
    );
    let mut data = vec![
        (
            "ref",
            obj(vec![
                ("kind", w("source")),
                ("id", source_of(vocab, &source)),
            ]),
        ),
        ("response_format", w(format_word)),
        ("instrument", instrument_fields(host, vocab, cfg)),
        ("source", source_of(vocab, &source)),
    ];
    data.extend(tail);
    let (token, subject, version) = instrument_version(host, ledger, vocab, cfg);
    env.host(version_line(&token, &subject, true));
    data.push(("version", version));
    attach(&mut env, latch, claimed || seen, obj(data));
    env
}

fn explain_instrument(
    host: &Host,
    latch: &mut HostLatch,
    ledger: &dyn VersionLedger,
    vocab: &Vocab,
    cfg: &InstrumentConfig,
    format_word: &'static str,
    detailed: bool,
) -> Envelope {
    let mut env = Envelope::default();
    let sources: Vec<&String> = host
        .slot(cfg.id.as_str())
        .map(|s| s.channels().keys().collect())
        .unwrap_or_default();
    // The channels seen are what the device reported (#415 review): listing
    // any reports to the latch (design 8).
    let seen = !sources.is_empty();
    let head = format!(
        "explain {}: an instrument entry (kind {}, polled every {} ms), {} channel(s) seen: {}",
        cfg.id,
        cfg.kind.as_str(),
        cfg.poll_ms,
        sources.len(),
        if sources.is_empty() {
            "none yet".to_owned()
        } else {
            sources
                .iter()
                .map(|s| source_text(vocab, s))
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    if seen {
        env.claim(latch, Origin::Device, head);
    } else {
        env.host(head);
    }
    env.host(clock_line(host, "its readings are"));
    let (tail, claimed) = config_and_pairs(
        host,
        latch,
        vocab,
        &mut env,
        cfg,
        Touch::Instrument(cfg.id.as_str()),
        detailed,
    );
    let mut data = vec![
        (
            "ref",
            obj(vec![
                ("kind", w("instrument")),
                ("id", name_of(vocab, cfg.id.as_str())),
            ]),
        ),
        ("response_format", w(format_word)),
        ("instrument", instrument_fields(host, vocab, cfg)),
        (
            "channels",
            Sterile::list(
                sources
                    .iter()
                    .map(|s| obj(vec![("source", source_of(vocab, s))]))
                    .collect(),
            ),
        ),
    ];
    data.extend(tail);
    let (token, subject, version) = instrument_version(host, ledger, vocab, cfg);
    env.host(version_line(&token, &subject, true));
    data.push(("version", version));
    attach(&mut env, latch, claimed || seen, obj(data));
    env
}

/// How many readings of each tier, in the order of [`TIER_KEYS`].
fn tier_counts(readings: &[Reading]) -> [u64; 5] {
    let mut c = [0u64; 5];
    for r in readings {
        let i = match r.trust() {
            Trust::Measured => 0,
            Trust::OperatorAttested => 1,
            Trust::Documented => 2,
            Trust::AgentInferred => 3,
            Trust::Unverified => 4,
        };
        c[i] = c[i].saturating_add(1);
    }
    c
}

fn explain_handle(
    host: &Host,
    latch: &mut HostLatch,
    store: &Store<Snapshot>,
    ledger: &dyn VersionLedger,
    vocab: &Vocab,
    r: &str,
    detailed: bool,
) -> Envelope {
    let format_word = if detailed { "detailed" } else { "concise" };
    let Some(handle) = Handle::parse(r).filter(|h| h.kind() == HandleKind::Read) else {
        return failure(TOOL, "bad_handle", "not a handle: expected rd-N");
    };
    let Some((_, snapshot)) = store.get(handle) else {
        return failure(TOOL, "no_such_handle", "no such handle in this session");
    };
    let Some(cfg) = instrument(host, snapshot.instrument.as_str()) else {
        return failure(TOOL, "no_such_handle", "no such handle in this session");
    };
    let mut env = Envelope::default();
    env.host(format!(
        "explain {handle}: a stored set of readings from instrument {} (kind {}), {} channel(s)",
        cfg.id,
        cfg.kind.as_str(),
        snapshot.channels.len()
    ));
    env.host(clock_line(host, "its readings were"));
    env.host(evidence_line(handle, &snapshot.content_hash));
    // What a device reported: quantities, units and tiers per channel. These
    // report to the latch, as `read` does for the readings themselves.
    let mut channels: Vec<Sterile> = Vec::new();
    for (source, readings) in &snapshot.channels {
        let counts = tier_counts(readings);
        let last = readings.last();
        let quantity = last.map_or("", |l| l.quantity().as_str());
        let unit = last.and_then(Reading::unit);
        env.claim(
            latch,
            Origin::Device,
            format!(
                "channel {}: quantity {}, unit {}, {} reading(s) kept; per tier: {}",
                source_text(vocab, source),
                quantity_text(vocab, quantity),
                unit_text(vocab, unit),
                readings.len(),
                TIER_KEYS
                    .iter()
                    .zip(counts)
                    .map(|(k, c)| format!("{} {c}", tier_name_of(k)))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        );
        channels.push(obj(vec![
            ("source", source_of(vocab, source)),
            ("q", quantity_of(vocab, quantity)),
            ("u", unit_of(vocab, unit)),
            ("readings", count(readings.len())),
            (
                "tiers",
                obj(TIER_KEYS
                    .iter()
                    .zip(counts)
                    .map(|(k, c)| (*k, n(c)))
                    .collect()),
            ),
        ]));
    }
    let (tail, _) = config_and_pairs(
        host,
        latch,
        vocab,
        &mut env,
        cfg,
        Touch::Instrument(cfg.id.as_str()),
        detailed,
    );
    let mut data = vec![
        (
            "ref",
            obj(vec![("kind", w("handle")), ("id", handle_of(handle))]),
        ),
        ("response_format", w(format_word)),
        ("instrument", instrument_fields(host, vocab, cfg)),
        ("handle", handle_of(handle)),
        ("evidence", evidence_of(handle, &snapshot.content_hash)),
        ("channels", Sterile::list(channels)),
    ];
    data.extend(tail);
    // A stored set never changes: its version is the handle's, as in
    // session_query.
    let subject = handle.to_string();
    let (token, version) = fixed_version(ledger, vocab, &subject, &snapshot.content_hash, true);
    env.host(version_line(&token, &subject, true));
    data.push(("version", version));
    // A stored set is always a device's report: the structured half reports.
    attach(&mut env, latch, true, obj(data));
    env
}

/// A tier key (`operator_attested`) as the text half writes the tier
/// (`operator-attested`).
fn tier_name_of(key: &str) -> &'static str {
    match key {
        "measured" => tier_name(Trust::Measured),
        "operator_attested" => tier_name(Trust::OperatorAttested),
        "documented" => tier_name(Trust::Documented),
        "agent_inferred" => tier_name(Trust::AgentInferred),
        _ => tier_name(Trust::Unverified),
    }
}

// ---- output schema --------------------------------------------------------

fn s_id_or_null() -> Value {
    json!({ "type": ["string", "null"], "pattern": "^[A-Za-z0-9_./-]{1,128}$" })
}

/// The schema of `structuredContent.saw` for `explain`. Every field but the
/// two that name the question is optional: which are present depends on the
/// kind of ref (and on `response_format`, for the pairs' counts).
#[must_use]
pub fn output() -> Value {
    let tiers = s_object(
        json!({
            "measured": s_uint(), "operator_attested": s_uint(), "documented": s_uint(),
            "agent_inferred": s_uint(), "unverified": s_uint(),
        }),
        &TIER_KEYS,
    );
    let codes: Vec<&str> = REFUSALS.iter().map(|x| x.code).collect();
    let rules: Vec<&str> = REFUSALS.iter().map(|x| x.rule_word).collect();
    let needs: Vec<&str> = REFUSALS.iter().map(|x| x.needs_word).collect();
    let tools: Vec<&str> = TOOLS.iter().map(|t| t.name).collect();
    let mut reasons: Vec<Value> = vec![Value::Null];
    reasons.extend(REASON_WORDS.iter().map(|r| json!(r)));
    let side = s_object(json!({ "source": s_source_or_null() }), &["source"]);
    output_schema(json!({
        "ref": s_object(
            json!({
                "kind": s_word(&["handle", "source", "instrument", "refusal"]),
                "id": s_id_or_null(),
            }),
            &["kind", "id"],
        ),
        "response_format": s_word(&["concise", "detailed"]),
        "instrument": s_object(
            json!({
                "id": s_id_or_null(),
                "kind": s_word(&KIND_WORDS),
                "poll_ms": s_uint(),
                "clock": s_word(&TIME_SOURCE_WORDS),
            }),
            &["id", "kind", "poll_ms", "clock"],
        ),
        "handle": s_id(),
        "evidence": s_evidence(),
        "source": s_source_or_null(),
        "channels": s_array(s_object(
            json!({
                "source": s_source_or_null(),
                "q": s_quantity_or_null(),
                "u": s_unit_or_null(),
                "readings": s_uint(),
                "tiers": tiers,
            }),
            &["source"],
        )),
        "rests_on": s_object(
            json!({
                "instrument_entry": s_id_or_null(),
                "pairs": s_array(s_id_or_null()),
                "measured_possible": { "type": "boolean" },
            }),
            &["instrument_entry", "pairs", "measured_possible"],
        ),
        "pairs": s_array(s_object(
            json!({
                "name": s_id_or_null(),
                "a": side.clone(),
                "b": side,
                "tolerance": s_object(
                    json!({ "relative_ppm": s_uint(), "absolute": s_dec_or_null(), "absolute_rounded": { "type": "boolean" } }),
                    &["relative_ppm", "absolute", "absolute_rounded"],
                ),
                "skew_ms": s_uint(),
                "age_ms": s_uint(),
                "status": s_word(&STATUS_WORDS),
                "reason": json!({ "type": ["string", "null"], "enum": reasons }),
                "checks": s_object(
                    json!({ "agree": s_uint(), "disagree": s_uint(), "not_comparable": s_uint() }),
                    &["agree", "disagree", "not_comparable"],
                ),
                "last_check_at": s_time_or_null(),
            }),
            &["name", "a", "b", "tolerance", "skew_ms", "age_ms", "status", "reason"],
        )),
        "version": s_version(),
        "refusal": s_object(
            json!({
                "code": s_word(&codes),
                "tools": s_array(s_word(&tools)),
                "rule": s_word(&rules),
                "needs": s_word(&needs),
            }),
            &["code", "tools", "rule", "needs"],
        ),
    }))
}

/// The hash scheme named in a stored set's evidence line, for tests.
#[must_use]
pub fn evidence_scheme() -> String {
    String::from_utf8_lossy(EVIDENCE_TAG).into_owned()
}
