//! `wait_for` on the simulated bench (T.R.I.A.G.E. design, section 11). Sim
//! mode moves the clock one poll period per check and never sleeps, so every
//! wait here takes no real time and its deadline is in simulated time. The
//! simulated bench polls every 1000 ms.

use serde_json::{json, Value};

use sawbones_mcp::Server;
use sawbones_mvp_host::sim::SimWorld;
use sawbones_mvp_host::Bench;

fn server() -> Server<Bench> {
    let mut server = Server::with_backend(Bench::sim(SimWorld::new().unwrap()).unwrap());
    server
        .handle(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .unwrap();
    server
}

fn request(arguments: &Value, meta: Option<Value>) -> String {
    let mut params = json!({ "name": "wait_for", "arguments": arguments });
    if let Some(m) = meta {
        params["_meta"] = m;
    }
    json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params }).to_string()
}

fn wait(server: &mut Server<Bench>, arguments: &Value) -> Value {
    let reply = server.handle(request(arguments, None).as_bytes()).unwrap();
    let v: Value = serde_json::from_str(&reply).unwrap();
    v["result"].clone()
}

fn text(r: &Value) -> String {
    r["content"][0]["text"].as_str().unwrap().to_owned()
}

fn saw(r: &Value) -> &Value {
    &r["structuredContent"]["saw"]
}

fn cond(source: &str, cmp: &str, value: &str) -> Value {
    json!({ "source": source, "cmp": cmp, "value": value })
}

fn refused(arguments: &Value, code: &str) {
    let mut s = server();
    let r = wait(&mut s, arguments);
    assert_eq!(r["isError"], true, "{arguments}: {r}");
    assert_eq!(saw(&r)["error"]["code"], code, "{arguments}: {r}");
}

#[test]
fn a_condition_that_holds_now_is_met_at_once() {
    let mut s = server();
    let r = wait(
        &mut s,
        &json!({ "any": [cond("meter/primary", "gt", "1")], "timeout_s": 5 }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let t = text(&r);
    assert!(t.starts_with("met: 0, waited 0 ms"), "{t}");
    assert!(t.contains("condition 0: meter/primary > 1"), "{t}");
    assert!(t.contains("last 5.0123 V"), "{t}");
    let d = saw(&r);
    assert_eq!(d["tool"], "wait_for");
    assert_eq!(d["outcome"], "met");
    assert_eq!(d["met"], 0);
    assert_eq!(d["waited_ms"], 0);
    assert_eq!(d["conditions"][0]["v"], "5.0123");
    assert_eq!(d["conditions"][0]["state"], "fresh");
    assert_eq!(d["conditions"][0]["holds"], true);
}

#[test]
fn the_first_condition_to_hold_wins() {
    let mut s = server();
    let r = wait(
        &mut s,
        &json!({ "any": [
            cond("meter/primary", "lt", "1"),
            cond("meter/primary", "gt", "1"),
            cond("meter/primary", "gt", "2"),
        ], "timeout_s": 5 }),
    );
    assert_eq!(saw(&r)["met"], 1, "{r}");
}

#[test]
fn a_condition_the_values_satisfy_after_a_few_steps_is_met_then() {
    // The simulated iron's tip is 350 for four polls, then dips to 330.
    let mut s = server();
    let r = wait(
        &mut s,
        &json!({ "any": [cond("iron/tip", "lt", "340")], "timeout_s": 30 }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let d = saw(&r);
    assert_eq!(d["outcome"], "met", "{r}");
    assert!(d["waited_ms"].as_u64().unwrap() > 0, "{r}");
    assert!(d["waited_ms"].as_u64().unwrap() < 30_000, "{r}");
    let v: f64 = d["conditions"][0]["v"].as_str().unwrap().parse().unwrap();
    assert!(v < 340.0, "{r}");
}

#[test]
fn between_and_outside_take_both_limits() {
    let mut s = server();
    let r = wait(
        &mut s,
        &json!({ "any": [{ "source": "meter/primary", "cmp": "between", "low": "5.0123", "high": "6" }], "timeout_s": 1 }),
    );
    assert_eq!(saw(&r)["outcome"], "met", "both limits are included: {r}");
    let r = wait(
        &mut s,
        &json!({ "any": [{ "source": "meter/primary", "cmp": "outside", "low": "5.0123", "high": "6" }], "timeout_s": 1 }),
    );
    assert_eq!(saw(&r)["outcome"], "timed_out", "{r}");
    let r = wait(
        &mut s,
        &json!({ "any": [{ "source": "meter/primary", "cmp": "outside", "low": "5.1", "high": "6" }], "timeout_s": 1 }),
    );
    assert_eq!(saw(&r)["outcome"], "met", "{r}");
}

#[test]
fn for_ms_needs_a_span_of_fresh_readings_that_all_held() {
    let mut s = server();
    // Always true: met only once the readings that held span 50 s.
    let r = wait(
        &mut s,
        &json!({ "any": [{ "source": "meter/primary", "cmp": "gt", "value": "1", "for_ms": 50000 }], "timeout_s": 110 }),
    );
    let d = saw(&r);
    assert_eq!(d["outcome"], "met", "{r}");
    assert!(d["waited_ms"].as_u64().unwrap() >= 50_000, "{r}");
    assert!(
        d["conditions"][0]["held_ms"].as_u64().unwrap() >= 50_000,
        "{r}"
    );
    // Without for_ms the same condition needs no span.
    let r = wait(
        &mut s,
        &json!({ "any": [cond("meter/primary", "gt", "1")], "timeout_s": 110 }),
    );
    assert_eq!(saw(&r)["waited_ms"], 0);
    // The iron's tip holds at 345 or more for a few polls at a time, then
    // dips: a span of 100 s never builds, and the dip resets it.
    let r = wait(
        &mut s,
        &json!({ "any": [{ "source": "iron/tip", "cmp": "ge", "value": "345", "for_ms": 100000 }], "timeout_s": 110 }),
    );
    let d = saw(&r);
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(d["outcome"], "timed_out", "{r}");
    assert!(
        d["conditions"][0]["held_ms"].as_u64().unwrap() < 100_000,
        "{r}"
    );
}

#[test]
fn a_timeout_is_a_normal_result_with_the_state_of_each_condition() {
    let mut s = server();
    let r = wait(
        &mut s,
        &json!({ "any": [cond("meter/primary", "lt", "1"), cond("iron/tip", "gt", "1000")], "timeout_s": 2, "response_format": "detailed" }),
    );
    assert_eq!(r["isError"], false, "{r}");
    let t = text(&r);
    assert!(t.starts_with("timed_out, waited 2000 ms of 2000 ms"), "{t}");
    assert!(t.contains("condition 0: meter/primary < 1"), "{t}");
    assert!(t.contains("does not hold, held 0 ms"), "{t}");
    assert!(t.contains("received 2026-12-08T"), "{t}");
    let d = saw(&r);
    assert_eq!(d["outcome"], "timed_out");
    assert_eq!(d["met"], Value::Null);
    assert_eq!(d["waited_ms"], 2000);
    assert_eq!(d["timeout_ms"], 2000);
    let c = &d["conditions"][0];
    assert_eq!(c["v"], "5.0123");
    assert_eq!(c["holds"], false);
    assert_eq!(c["held_ms"], 0);
    assert!(c["age_ms"].is_u64());
}

#[test]
fn a_stale_reading_never_holds_and_resets_the_span() {
    let mut s = server();
    // The meter drops off the bus: its readings turn stale and the
    // condition, true on the last value, does not hold.
    s.backend().world().unwrap().set_meter_unplugged(true);
    let r = wait(
        &mut s,
        &json!({ "any": [cond("meter/primary", "gt", "1")], "timeout_s": 20 }),
    );
    let d = saw(&r);
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(d["outcome"], "timed_out", "{r}");
    assert_ne!(d["conditions"][0]["state"], "fresh", "{r}");
    assert_eq!(d["conditions"][0]["holds"], false, "{r}");
    assert_eq!(d["conditions"][0]["held_ms"], 0, "{r}");
}

#[test]
fn a_timeout_over_110_s_or_under_1_s_is_refused() {
    for t in [111, 0, -1, 100_000] {
        refused(
            &json!({ "any": [cond("meter/primary", "gt", "1")], "timeout_s": t }),
            "timeout_out_of_range",
        );
    }
    let mut s = server();
    let r = wait(
        &mut s,
        &json!({ "any": [cond("meter/primary", "lt", "1")], "timeout_s": 110 }),
    );
    assert_eq!(r["isError"], false, "110 is the most: {r}");
    assert_eq!(saw(&r)["waited_ms"], 110_000);
}

#[test]
fn job_approval_and_person_conditions_are_not_in_this_phase() {
    for c in [
        json!({ "job": "job-1" }),
        json!({ "approval": "ap-1" }),
        json!({ "person": "pn-1" }),
    ] {
        refused(&json!({ "any": [c], "timeout_s": 1 }), "not_in_this_phase");
    }
}

#[test]
fn a_cursor_condition_is_not_built_yet() {
    refused(
        &json!({ "any": [{ "changed": "c-1" }], "timeout_s": 1 }),
        "cursor_not_built",
    );
}

#[test]
fn an_unknown_source_is_refused_and_so_is_a_tap() {
    for source in [
        "nope/primary",
        "meter/zzz",
        "solar_tap/capturing",
        "meter",
        "a/b/c",
    ] {
        refused(
            &json!({ "any": [cond(source, "gt", "1")], "timeout_s": 1 }),
            "unknown_source",
        );
    }
}

#[test]
fn a_float_an_exponent_or_a_sign_is_a_bad_decimal() {
    for value in [
        json!(1),
        json!(0.5),
        json!("1e3"),
        json!("+5"),
        json!("5."),
        json!(".5"),
        json!("0x1"),
    ] {
        refused(
            &json!({ "any": [{ "source": "meter/primary", "cmp": "gt", "value": value }], "timeout_s": 1 }),
            "bad_decimal",
        );
    }
    refused(
        &json!({ "any": [{ "source": "meter/primary", "cmp": "between", "low": "1", "high": 2.5 }], "timeout_s": 1 }),
        "bad_decimal",
    );
}

#[test]
fn malformed_calls_are_invalid_arguments() {
    let ok = cond("meter/primary", "gt", "1");
    for args in [
        json!({}),
        json!({ "any": [] }),
        json!({ "any": [ok, ok, ok, ok, ok] }),
        json!({ "any": [ok], "extra": 1 }),
        json!({ "any": [ok], "timeout_s": "5" }),
        json!({ "any": [ok], "timeout_s": 1.5 }),
        json!({ "any": [ok], "response_format": "loud" }),
        json!({ "any": [{ "source": "meter/primary", "cmp": "near", "value": "1" }] }),
        json!({ "any": [{ "source": "meter/primary", "cmp": "gt" }] }),
        json!({ "any": [{ "source": "meter/primary", "cmp": "gt", "value": "1", "low": "0" }] }),
        json!({ "any": [{ "source": "meter/primary", "cmp": "between", "low": "2", "high": "1" }] }),
        json!({ "any": [{ "source": "meter/primary", "cmp": "gt", "value": "1", "for_ms": 110001 }] }),
        json!({ "any": [{ "source": "meter/primary", "cmp": "gt", "value": "1", "for_ms": -1 }] }),
        json!({ "any": [{ "source": "meter/primary", "cmp": "gt", "value": "1", "bogus": 1 }] }),
        json!({ "any": [{ "source": "meter/primary", "job": "job-1" }] }),
        json!({ "any": [{}] }),
        json!({ "any": ["x"] }),
    ] {
        refused(&args, "invalid_arguments");
    }
}

#[test]
fn the_values_and_the_outcome_are_reported_to_the_latch_as_read_is() {
    let mut s = server();
    let r = wait(
        &mut s,
        &json!({ "any": [cond("meter/primary", "gt", "1")], "timeout_s": 1 }),
    );
    let d = saw(&r);
    assert_eq!(d["outside_text"]["reported_to_latch"], true, "{r}");
    assert_eq!(d["outside_text"]["fenced_in_text"], false);
    assert_eq!(d["latch"]["state"], "tripped");
    assert_eq!(d["latch"]["by"], "device_input");
    assert!(
        text(&r).contains("latch: tripped by device input"),
        "{}",
        text(&r)
    );
    // A timeout that saw readings is reported too: not-met is derived from
    // them.
    let r = wait(
        &mut s,
        &json!({ "any": [cond("meter/primary", "lt", "1")], "timeout_s": 1 }),
    );
    assert_eq!(saw(&r)["outside_text"]["reported_to_latch"], true, "{r}");
    // A refusal holds no device value.
    let r = wait(&mut s, &json!({ "any": [], "timeout_s": 1 }));
    assert_eq!(saw(&r)["outside_text"]["reported_to_latch"], false, "{r}");
}

#[test]
fn progress_is_sent_with_a_token_every_five_seconds_and_before_the_reply() {
    let mut s = server();
    let args = json!({ "any": [cond("meter/primary", "lt", "1")], "timeout_s": 12 });
    for token in [json!("t-1"), json!(7)] {
        let mut notes: Vec<Value> = Vec::new();
        let reply = s
            .handle_with(
                request(&args, Some(json!({ "progressToken": token }))).as_bytes(),
                &mut |line| notes.push(serde_json::from_str(&line).unwrap()),
            )
            .unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["isError"], false);
        assert!(notes.len() >= 2, "12 s at one every 5 s: {notes:?}");
        let mut last = 0;
        for n in &notes {
            assert_eq!(n["method"], "notifications/progress");
            assert!(n.get("id").is_none(), "a notification has no id");
            assert_eq!(n["params"]["progressToken"], token);
            assert_eq!(n["params"]["total"], 12_000);
            let p = n["params"]["progress"].as_u64().unwrap();
            assert!(p >= last + 5000 || last == 0, "{notes:?}");
            last = p;
            let m = n["params"]["message"].as_str().unwrap();
            assert!(!m.contains("5.0123"), "no device value in progress: {m}");
        }
    }
    // No token: no notification. A token of another type: none either.
    for meta in [
        None,
        Some(json!({})),
        Some(json!({ "progressToken": 1.5 })),
        Some(json!({ "progressToken": null })),
    ] {
        let mut notes: Vec<String> = Vec::new();
        s.handle_with(request(&args, meta).as_bytes(), &mut |l| notes.push(l))
            .unwrap();
        assert!(notes.is_empty(), "{notes:?}");
    }
}

#[test]
fn the_tool_is_listed_read_class_with_both_schemas() {
    let tool = sawbones_mvp_host::tools::find("wait_for").unwrap();
    assert_eq!(tool.title, "Wait for a condition");
    assert!(tool.description.starts_with("Wait, block"));
    assert!(tool
        .description
        .contains("Reported to the taint latch, as read is."));
    assert!(tool.output_schema().is_some());
    let schema = tool.input_schema();
    assert_eq!(schema["properties"]["timeout_s"]["maximum"], 110);
    assert_eq!(schema["properties"]["any"]["maxItems"], 4);
}
