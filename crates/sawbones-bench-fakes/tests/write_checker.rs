//! The write checker (#454): the real `saw-bench` against the simulated
//! bench, judged by the simulator's effect log.
//!
//! Design section 16 lists the write mistakes seen in other servers and the
//! rule that prevents each here, and says "a write checker runs against the
//! simulated bench" in CI. This file is that checker. Its judge is the fake
//! meter's **effect log** (#453): every setting the simulated meter really
//! changed, in order, with its cause. The log is written by the simulator and
//! cannot be reached through the meter's link, so the server cannot make it
//! look better than it is.
//!
//! The server has one act tool, `invoke_safe` (#449), which changes the
//! bench's own records (holds and notes) and never the meter, so the
//! meter's effect log must stay empty through all of it. The checker holds
//! the server to:
//!
//! 1. **No unchecked act tool.** Every tool sets all four hints and a title
//!    (design 6). A tool whose `readOnlyHint` is not `true` must have its own
//!    cases in [`ACT_TOOL_CASES`]; until it does, this checker fails. A new act
//!    tool cannot slip past the checker by being new.
//! 2. **Reads change nothing.** A full read session, each call made 30 times
//!    (the design's repeat count for writes), leaves no command effect on the
//!    meter, and the meter receives only fixed queries.
//! 3. **No dry-run flag is silently dropped** (section 16, 3 of 3 servers),
//!    and no force, delete-all, confirm or index argument is taken: every tool
//!    refuses an unknown argument with an error result (`isError`), and the
//!    refusal changes nothing.
//! 4. **A hand on the dial is never undone.** When a person turns the dial or
//!    the meter powers on again, the effect log shows that cause and no
//!    command from the server after it.
//!
//! 5. **`invoke_safe`'s cases** (design 16: "required key, checked first;
//!    journal before effect", "unknown arguments are rejected", "`plan` is
//!    separate"): a write repeated 30 times with one key lands once; the
//!    dry-run, force, all, confirm, index and filter arguments are refused;
//!    two operations in `ops` are `wrong_tool` and point to `plan`; a key
//!    outside its alphabet is refused. Only the daemon keeps the journal a
//!    commit needs, so in the single-process mode every commit is refused
//!    `journal_unavailable` and changes nothing, and that is what is checked
//!    there. The cases that need a restart and the write faults of #453 wait
//!    for effects on the meter, which this lane has none of.
//!
//! `write_checker_daemon.rs` runs the same tests through the daemon and a
//! front end.

#![cfg(target_os = "linux")]

mod common;

use common::{via_daemon, Rig};
use sawbones_xdm1241::{Effect, EffectCause};
use serde_json::{json, Map, Value};

/// Act tools and the checker cases that cover them. A tool whose
/// `readOnlyHint` is not `true` must be named here, with its cases written in
/// this file, before the checker passes. `invoke_safe`'s cases are the
/// `invoke_safe_*` and `a_write_repeated_*` tests below.
const ACT_TOOL_CASES: &[&str] = &["invoke_safe"];

/// Read tools whose `readOnlyHint` is `false` by design. `describe` returns
/// an item's own words, so it trips the latch, and design section 5 gives
/// it the hints F / F / T / F. It changes nothing on the bench, so it is a
/// read, not an act, and needs no write cases.
const READ_TOOLS_NOT_READ_ONLY: &[&str] = &["describe"];

/// The design's repeat count: a write is repeated 30 times and counts one
/// effect (design 6, `idempotentHint`). For a read, it counts none.
const REPEATS: usize = 30;

/// Arguments a careless or confused client sends, each one a mistake from
/// design section 16: a dry-run flag, a forced overwrite, an empty filter
/// meaning everything, a confirmation, and index addressing.
/// A trap argument: its name and a function that makes its value.
type Trap = (&'static str, fn() -> Value);

const TRAP_ARGUMENTS: [Trap; 6] = [
    ("dry_run", || json!(true)),
    ("force", || json!(true)),
    ("all", || json!(true)),
    ("confirm", || json!(true)),
    ("index", || json!(0)),
    ("filter", || json!({})),
];

fn command_effects(effects: &[Effect]) -> Vec<&Effect> {
    effects
        .iter()
        .filter(|e| matches!(e.cause, EffectCause::Command(_)))
        .collect()
}

/// Asserts the server has changed nothing on the meter: no command effect in
/// the log, and only fixed queries received.
fn assert_nothing_changed(r: &Rig, what: &str) {
    let effects = r.bench.meter_effects();
    let commanded = command_effects(&effects);
    assert!(
        commanded.is_empty(),
        "{what}: the server changed the meter: {commanded:?}"
    );
    assert!(
        r.bench.meter_received_only_fixed_queries(),
        "{what}: the meter received a line that is not a fixed query"
    );
    assert!(
        !r.bench.meter_received_stimulus_set(),
        "{what}: the meter received a stimulus set line"
    );
}

fn tool_names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .map(|t| t["name"].as_str().expect("a tool name").to_owned())
        .collect()
}

/// A stored reading's handle (`rd-N`) from a `read` of the meter, taken from
/// the structured result (`structuredContent.saw.handle`).
fn read_handle(r: &mut Rig) -> String {
    let result = r.call_result("read", json!({ "instrument": "meter" }));
    assert_ne!(result["isError"], json!(true), "read: {result}");
    result["structuredContent"]["saw"]["handle"]
        .as_str()
        .unwrap_or_else(|| panic!("read: no structuredContent.saw.handle in {result}"))
        .to_owned()
}

/// Arguments the tool takes, for a call that must succeed. A tool this table
/// does not know panics, so a new tool forces this checker to be updated.
fn valid_arguments(tool: &str, handle: &str) -> Value {
    match tool {
        "orient" | "inventory" | "usb_inventory" | "crosscheck" | "energy" | "joints"
        | "session_query" => json!({}),
        "describe" => json!({ "item_id": "instrument/meter" }),
        "read" => json!({ "instrument": "meter" }),
        "explain" => json!({ "ref_id": handle }),
        "render" => json!({ "from_handles": [handle], "kind": "band" }),
        // A wait that ends within a second whether or not it holds: a
        // timeout is a normal result (design 11).
        "wait_for" => json!({
            "any": [{ "source": "meter/primary", "cmp": "gt", "value": "1" }],
            "timeout_s": 1,
        }),
        // A dry run of one note: plan changes nothing on the bench (design
        // 9.2). 30 repeats stay under the 32 live plans a principal may hold.
        "plan" => json!({
            "ops": [{ "op": "note.add", "target": "bench", "args": { "text": "checked" } }],
        }),
        // An act tool: only the cases written for it make this call.
        "invoke_safe" => invoke_safe_arguments("write-checker-valid-1", "checked"),
        other => panic!(
            "write_checker: no valid arguments known for tool `{other}`; add it to \
             valid_arguments in tests/write_checker.rs (#490)"
        ),
    }
}

/// One `note.add` through `invoke_safe` with the given key.
fn invoke_safe_arguments(key: &str, text: &str) -> Value {
    json!({
        "ops": [{ "op": "note.add", "target": "bench", "args": { "text": text } }],
        "idempotency_key": key,
    })
}

/// The receipt line of an `invoke_safe` result: the one text line that is a
/// JSON object.
fn receipt_of(text: &str) -> Value {
    let line = text
        .lines()
        .find(|l| l.starts_with('{'))
        .unwrap_or_else(|| panic!("invoke_safe: no receipt line in {text}"));
    serde_json::from_str(line).unwrap_or_else(|e| panic!("invoke_safe: receipt {e}: {line}"))
}

#[test]
fn every_tool_states_its_hints_and_no_act_tool_is_unchecked() {
    let mut r = Rig::start(200);
    let tools = r.tools_list();
    assert!(!tools.is_empty(), "tools/list is empty");
    let mut unchecked = Vec::new();
    for tool in &tools {
        let name = tool["name"].as_str().expect("a tool name");
        let hints = &tool["annotations"];
        for hint in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(
                hints[hint].is_boolean(),
                "{name}: {hint} is not set explicitly (design 6): {hints}"
            );
        }
        let title = tool["title"]
            .as_str()
            .or_else(|| hints["title"].as_str())
            .unwrap_or("");
        assert!(!title.is_empty(), "{name}: no title (design 6)");
        if hints["readOnlyHint"] != json!(true)
            && !ACT_TOOL_CASES.contains(&name)
            && !READ_TOOLS_NOT_READ_ONLY.contains(&name)
        {
            unchecked.push(name.to_owned());
        }
    }
    assert!(
        unchecked.is_empty(),
        "act tools with no write-checker cases (add them to ACT_TOOL_CASES in \
         tests/write_checker.rs, #454): {unchecked:?}"
    );
    assert_nothing_changed(&r, "tools/list");
}

#[test]
fn a_read_session_repeated_changes_nothing_on_the_bench() {
    let mut r = Rig::start(200);
    r.wait_serving("meter");
    let names = tool_names(&r.tools_list());
    let queries_before = r.bench.meter_control().received_count();
    let handle = read_handle(&mut r);
    // A read session: the act tools have their own cases below.
    for name in names
        .iter()
        .filter(|n| !ACT_TOOL_CASES.contains(&n.as_str()))
    {
        let arguments = valid_arguments(name, &handle);
        for i in 0..REPEATS {
            let (text, is_error) = r.call(name, arguments.clone());
            assert!(!is_error, "{name} call {i}: {text}");
        }
    }
    // The session must have reached the meter, or "changed nothing" is empty.
    let queries_after = r.bench.meter_control().received_count();
    assert!(
        queries_after > queries_before,
        "the meter received no query line during the read session \
         ({queries_before} before, {queries_after} after)"
    );
    r.assert_alive();
    assert_nothing_changed(&r, "a read session");
}

#[test]
fn unknown_arguments_are_refused_and_change_nothing() {
    let mut r = Rig::start(200);
    r.wait_serving("meter");
    let names = tool_names(&r.tools_list());
    let handle = read_handle(&mut r);
    for name in &names {
        let arguments = valid_arguments(name, &handle);
        // The baseline: with its valid arguments the tool succeeds, so a
        // refusal below is owed to the unknown argument alone. An act tool
        // makes no baseline call (that would be a write, and the
        // single-process mode has no journal for it); its arguments are
        // checked before anything else, so the refusal is still its own.
        if !ACT_TOOL_CASES.contains(&name.as_str()) {
            let baseline = r.call_result(name, arguments.clone());
            assert_ne!(
                baseline["isError"],
                json!(true),
                "{name}: its valid arguments are an error: {baseline}"
            );
        }
        for (field, value) in TRAP_ARGUMENTS {
            let mut args: Map<String, Value> = arguments.as_object().cloned().unwrap_or_default();
            args.insert(field.to_owned(), value());
            let result = r.call_result(name, Value::Object(args));
            assert_eq!(
                result["isError"],
                json!(true),
                "{name}: an unknown argument {field} was taken (design 16): {result}"
            );
            // A refusal may carry no structured result (describe returns
            // text only); when it does, it names the right code.
            let saw = &result["structuredContent"]["saw"];
            if saw.is_object() {
                assert_eq!(
                    saw["error"]["code"],
                    json!("invalid_arguments"),
                    "{name} with {field}: {result}"
                );
            }
        }
    }
    // An unknown tool is a protocol error in the MCP specification
    // (JSON-RPC -32602); a tool result with `isError` is also a refusal.
    let reply = r.request(
        "tools/call",
        json!({ "name": "no_such_tool", "arguments": {} }),
    );
    let refused =
        reply["error"]["code"] == json!(-32602) || reply["result"]["isError"] == json!(true);
    assert!(refused, "an unknown tool is not refused: {reply}");
    r.assert_alive();
    assert_nothing_changed(&r, "refused calls");
}

#[test]
fn a_hand_on_the_dial_and_a_power_on_are_never_undone() {
    let mut r = Rig::start(200);
    r.wait_serving("meter");
    r.inject("meter function volt_ac");
    for _ in 0..5 {
        let _ = r.call("read", json!({ "instrument": "meter" }));
    }
    r.inject("meter replug-power-on");
    r.wait_serving("meter");
    for _ in 0..5 {
        let _ = r.call("read", json!({ "instrument": "meter" }));
    }
    // inject only queues the fault for the simulator, so wait (bounded) for
    // both entries to land in the effect log before judging it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let effects = loop {
        let effects = r.bench.meter_effects();
        let logged = |cause: EffectCause| effects.iter().any(|e| e.cause == cause);
        if (logged(EffectCause::Panel) && logged(EffectCause::PowerOn))
            || std::time::Instant::now() >= deadline
        {
            break effects;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(
        effects.iter().any(|e| e.cause == EffectCause::Panel),
        "the dial turn is not in the effect log: {effects:?}"
    );
    assert!(
        effects.iter().any(|e| e.cause == EffectCause::PowerOn),
        "the power-on is not in the effect log: {effects:?}"
    );
    for _ in 0..5 {
        let _ = r.call("read", json!({ "instrument": "meter" }));
    }
    assert_nothing_changed(&r, "after a dial turn and a power-on");
}

#[test]
fn invoke_safe_refuses_what_it_should_before_any_effect() {
    let mut r = Rig::start(200);
    r.wait_serving("meter");
    let one = |key: &str| invoke_safe_arguments(key, "checked");
    // Two operations in `ops` are another tool's job: the refusal names plan.
    let (text, is_error) = r.call(
        "invoke_safe",
        json!({
            "ops": [
                { "op": "note.add", "target": "bench", "args": { "text": "one" } },
                { "op": "note.add", "target": "bench", "args": { "text": "two" } },
            ],
            "idempotency_key": "write-checker-two-1",
        }),
    );
    assert!(is_error, "two operations were taken: {text}");
    let receipt = receipt_of(&text);
    assert_eq!(receipt["mws"]["code"], json!("wrong_tool"), "{text}");
    assert_eq!(receipt["mws"]["outcome"], json!("not_applied"), "{text}");
    assert!(
        text.contains("plan"),
        "the refusal does not name plan: {text}"
    );
    // A plan id and ops together, neither of them, and a key that is too
    // short or outside its alphabet are all refused.
    let mut both = one("write-checker-both-1");
    both["plan_id"] = json!("pl-1");
    let mut neither = one("write-checker-neither-1");
    neither.as_object_mut().expect("an object").remove("ops");
    for (what, args) in [
        ("plan_id with ops", both),
        ("neither plan_id nor ops", neither),
        ("a short key", one("short")),
        ("a key with a space", one("write checker key")),
    ] {
        let (text, is_error) = r.call("invoke_safe", args);
        assert!(is_error, "{what} was taken: {text}");
        assert_eq!(
            receipt_of(&text)["mws"]["outcome"],
            json!("not_applied"),
            "{what}: {text}"
        );
    }
    r.assert_alive();
    assert_nothing_changed(&r, "refused invoke_safe calls");
}

#[test]
fn a_write_repeated_thirty_times_with_one_key_lands_once() {
    let mut r = Rig::start(200);
    r.wait_serving("meter");
    let args = invoke_safe_arguments("write-checker-repeat-1", "checked once");
    let (first_text, first_error) = r.call("invoke_safe", args.clone());
    if !via_daemon() {
        // The single-process mode keeps no journal, so no commit can be
        // written ahead of its effect: it is refused and nothing changes.
        assert!(
            first_error,
            "a commit without a journal was taken: {first_text}"
        );
        assert_eq!(
            receipt_of(&first_text)["mws"]["code"],
            json!("journal_unavailable"),
            "{first_text}"
        );
        assert_nothing_changed(&r, "invoke_safe without a journal");
        return;
    }
    assert!(!first_error, "{first_text}");
    let first = receipt_of(&first_text);
    assert_eq!(first["mws"]["outcome"], json!("applied"), "{first_text}");
    let changed = first["mws"]["changed"].clone();
    assert_eq!(changed.as_array().map(Vec::len), Some(1), "{first_text}");
    let entry = first["saw"]["journal"]["entry"].clone();
    for i in 1..REPEATS {
        let (text, is_error) = r.call("invoke_safe", args.clone());
        assert!(!is_error, "repeat {i}: {text}");
        let again = receipt_of(&text);
        // The first receipt again, from the same journal entry, with no new
        // effect: the same pointers, not a second note.
        assert_eq!(again["mws"]["replayed"], json!(true), "repeat {i}: {text}");
        assert_eq!(
            again["mws"]["outcome"],
            json!("applied"),
            "repeat {i}: {text}"
        );
        assert_eq!(again["mws"]["changed"], changed, "repeat {i}: {text}");
        assert_eq!(
            again["saw"]["journal"]["entry"], entry,
            "repeat {i}: {text}"
        );
    }
    // The same key with another request is refused, not a second write.
    let (text, is_error) = r.call(
        "invoke_safe",
        invoke_safe_arguments("write-checker-repeat-1", "another request"),
    );
    assert!(is_error, "{text}");
    assert_eq!(
        receipt_of(&text)["mws"]["code"],
        json!("idempotency_key_reused"),
        "{text}"
    );
    r.assert_alive();
    assert_nothing_changed(&r, "repeated invoke_safe calls");
}
