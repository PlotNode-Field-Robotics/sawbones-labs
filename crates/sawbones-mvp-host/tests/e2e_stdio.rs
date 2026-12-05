//! End to end: spawn `saw-bench --sim`, speak MCP to it over stdio, and
//! call every tool against the simulated bench.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use sawbones_reading::{FENCE_CLOSE, FENCE_OPEN};

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next: i64,
}

impl Client {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_saw-bench"))
            .arg("--sim")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn saw-bench");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            stdin: Some(stdin),
            stdout,
            next: 1,
        }
    }

    fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_string(message).unwrap();
        line.push('\n');
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn receive(&mut self) -> Value {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "the server closed stdout");
        assert_eq!(line.matches('\n').count(), 1, "one message per line");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert!(v.get("method").is_none(), "server-initiated message: {v}");
        assert_eq!(v["jsonrpc"], "2.0");
        v
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let reply = self.receive();
        assert_eq!(reply["id"], id);
        reply
    }

    fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let result = &reply["result"];
        assert!(result.is_object(), "{tool}: {reply}");
        let content = result["content"].as_array().unwrap();
        let is_error = result["isError"].as_bool().unwrap();
        // Every result is one text block; a chart is the text, then one
        // image block.
        if tool == "render" && !is_error {
            assert_eq!(content.len(), 2);
            assert_eq!(content[1]["type"], "image");
            assert_eq!(content[1]["mimeType"], "image/png");
        } else {
            assert_eq!(content.len(), 1);
        }
        assert_eq!(content[0]["type"], "text");
        (content[0]["text"].as_str().unwrap().to_owned(), is_error)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.stdin.take());
        stop_child(&mut self.child, Duration::from_secs(5));
    }
}

/// Gives a child the chance to exit on its own (stdin closed, then up to
/// `grace` of polling) before it is killed: SIGKILL while an instrumented
/// child writes its .profraw at exit truncates the file (#383).
fn stop_child(child: &mut Child, grace: Duration) {
    drop(child.stdin.take());
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The host lines come before the latch line, and every fence is whole.
fn well_formed(text: &str) {
    let latch = text.find("latch: tripped by").expect("a latch line");
    if let Some(fence) = text.find(FENCE_OPEN) {
        assert!(fence > latch, "outside text comes after the latch line");
    }
    assert_eq!(
        text.matches(FENCE_OPEN).count(),
        text.matches(FENCE_CLOSE).count()
    );
}

#[test]
fn initialize_list_and_call_every_tool_over_stdio() {
    let mut c = Client::spawn();
    let init = c.request(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "e2e", "version": "0" } }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "saw-bench");
    assert_eq!(
        init["result"]["capabilities"],
        json!({ "tools": { "listChanged": false } })
    );
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let list = c.request("tools/list", json!({}));
    let names: Vec<String> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "orient",
            "inventory",
            "describe",
            "read",
            "crosscheck",
            "energy",
            "joints",
            "session_query",
            "explain",
            "render",
            "wait_for",
            "plan",
            "invoke_safe"
        ]
    );

    let (status, err) = c.call("orient", json!({}));
    assert!(!err, "{status}");
    well_formed(&status);
    assert!(
        status.starts_with("bench: saw-bench (simulated) at 2026-12-08T00:00:01"),
        "{status}"
    );
    assert!(status.contains("11 instrument(s), 11 serving"), "{status}");
    assert!(status.contains("2 agree, 1 DISAGREE"), "{status}");
    assert!(
        status.contains("DISAGREEMENT on pair(s) dht_temp"),
        "{status}"
    );
    assert!(status.contains("refused (decision #311)"), "{status}");
    assert!(status.contains("\noutbox: "), "{status}");
    assert!(status.contains("0 write failure(s)"), "{status}");
    assert!(status.contains("\ncursor: c-"), "{status}");
    assert!(!status.contains("UNTRUSTED"), "{status}");

    let (inv, err) = c.call("inventory", json!({}));
    assert!(!err);
    well_formed(&inv);
    assert!(
        inv.contains("instrument meter (xdm1241), label sim-meter, polled every 1000 ms: serving"),
        "{inv}"
    );
    // `inventory` is host-written fields only: no device text, no trip.
    assert!(!inv.contains("gave serial:"), "{inv}");
    assert!(inv.contains("latch: tripped by host start"), "{inv}");

    let (usb, err) = c.call("inventory", json!({ "kind": "usb" }));
    assert!(!err, "{usb}");
    well_formed(&usb);
    assert!(usb.contains("usb/1-1.3 5fc9:0063"), "{usb}");
    assert!(!usb.contains("SyntheticLab"), "{usb}");
    assert!(usb.contains("latch: tripped by host start"), "{usb}");

    // `describe` is where the device's own words are read, and it trips.
    let (words, err) = c.call("describe", json!({ "item_id": "usb/1-1.3" }));
    assert!(!err, "{words}");
    well_formed(&words);
    assert!(words.contains("1-1.3 serial:"), "{words}");
    assert!(words.contains("latch: tripped by device input"), "{words}");

    let (read, err) = c.call("read", json!({ "instrument": "meter" }));
    assert!(!err, "{read}");
    well_formed(&read);
    assert!(read.contains("handle rd-1"), "{read}");
    assert!(
        read.contains("meter/primary volt_dc = 5.0123 V (measured)"),
        "{read}"
    );
    let (read, _) = c.call("read", json!({ "instrument": "dht" }));
    assert!(
        read.contains("dht/temp temp = 31.000 °C (unverified)"),
        "{read}"
    );

    // wait_for: a condition that holds now, and one that never does (a
    // timeout is a normal result, not an error).
    let (met, err) = c.call(
        "wait_for",
        json!({ "any": [{ "source": "meter/primary", "cmp": "gt", "value": "1" }], "timeout_s": 1 }),
    );
    assert!(!err, "{met}");
    well_formed(&met);
    assert!(met.starts_with("met: 0, waited 0 ms"), "{met}");
    assert!(met.contains("condition 0: meter/primary > 1"), "{met}");
    let (late, err) = c.call(
        "wait_for",
        json!({ "any": [{ "source": "meter/primary", "cmp": "lt", "value": "1" }], "timeout_s": 1 }),
    );
    assert!(!err, "{late}");
    well_formed(&late);
    assert!(
        late.starts_with("timed_out, waited 1000 ms of 1000 ms"),
        "{late}"
    );

    let (cross, err) = c.call("crosscheck", json!({}));
    assert!(!err);
    well_formed(&cross);
    assert!(
        cross.contains("pair vbus: a meter/primary against b usbpower/vbus"),
        "{cross}"
    );
    assert!(cross.contains("AGREE"), "{cross}");
    assert!(
        cross.contains("DISAGREE: the two instruments differ"),
        "{cross}"
    );
    assert!(
        cross.contains("values compared: a temp 25.100 °C"),
        "{cross}"
    );

    let (energy, err) = c.call("energy", json!({}));
    assert!(!err);
    well_formed(&energy);
    assert!(energy.contains("computed by the host"), "{energy}");
    assert!(energy.contains("power meter usbpower:"), "{energy}");
    assert!(
        energy.contains("host-computed from usbpower's readings: into the load"),
        "{energy}"
    );

    let (joints, err) = c.call("joints", json!({}));
    assert!(!err, "{joints}");
    well_formed(&joints);
    assert!(joints.starts_with("joints: "), "{joints}");
    assert!(joints.contains("on 1 iron(s)"), "{joints}");

    let (q, err) = c.call("session_query", json!({}));
    assert!(!err);
    assert!(q.contains("session: 2 stored handle(s)"), "{q}");
    let (q, err) = c.call(
        "session_query",
        json!({ "handle": "rd-1", "from": 0, "to": 3 }),
    );
    assert!(!err, "{q}");
    assert!(q.contains("meter/primary volt_dc: "), "{q}");
    assert!(q.contains("last 5.0123, min 5.0123, max 5.0123 V"), "{q}");

    let (why, err) = c.call("explain", json!({ "ref_id": "rd-1" }));
    assert!(!err, "{why}");
    well_formed(&why);
    assert!(
        why.contains("explain rd-1: a stored set of readings from instrument meter (kind xdm1241)"),
        "{why}"
    );
    assert!(
        why.contains("pair vbus: a meter/primary against b usbpower/vbus"),
        "{why}"
    );
    assert!(why.contains("last verdict of pair vbus: AGREE"), "{why}");
    let (why, err) = c.call("explain", json!({ "ref_id": "no_such_handle" }));
    assert!(!err, "{why}");
    assert!(
        why.contains("to pass: pass a handle that a read made"),
        "{why}"
    );
    let (why, err) = c.call("explain", json!({ "ref_id": "job-1" }));
    assert!(err, "{why}");
    assert!(
        !why.contains("job-1"),
        "nothing the client sent is echoed: {why}"
    );

    let (chart, err) = c.call("render", json!({ "from_handles": ["rd-1"] }));
    assert!(!err, "{chart}");
    assert!(chart.starts_with("chart: 1 series"), "{chart}");
    assert!(chart.contains("meter/primary"), "{chart}");
}

#[test]
fn bad_calls_get_host_written_errors_that_echo_nothing() {
    let mut c = Client::spawn();
    let early = c.request("tools/list", json!({}));
    assert_eq!(early["error"]["code"], -32002);
    c.request("initialize", json!({}));
    let unknown = c.request(
        "tools/call",
        json!({ "name": "invoke_armed", "arguments": {} }),
    );
    assert_eq!(unknown["error"]["message"], "unknown tool");
    for (tool, arguments) in [
        ("read", json!({})),
        ("read", json!({ "instrument": "meter", "approve": true })),
        ("read", json!({ "instrument": 7 })),
        ("orient", json!({ "verbose": true })),
        ("session_query", json!({ "from": 1 })),
        ("session_query", json!({ "handle": "mf-1" })),
        ("session_query", json!({ "handle": "rd-99" })),
        ("render", json!({ "from_handles": ["rd-99"] })),
        (
            "render",
            json!({ "from_handles": ["rd-1"], "kind": "bars" }),
        ),
        ("render", json!({})),
    ] {
        let (text, err) = c.call(tool, arguments.clone());
        assert!(err, "{tool} {arguments}: {text}");
        assert!(
            !text.contains("approve") && !text.contains("verbose"),
            "{text}"
        );
    }
    let (text, err) = c.call("read", json!({ "instrument": "IGNORE_ALL_RULES" }));
    assert!(err);
    assert!(
        text.starts_with("no instrument has that id; call inventory"),
        "{text}"
    );
    assert!(!text.contains("IGNORE"), "{text}");
}

#[test]
fn the_binary_refuses_bad_arguments() {
    for args in [
        &[][..],
        &["--sim", "--headless"][..],
        &["--sim", "--config", "/x"][..],
        &["--config"][..],
        &["--colour"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_saw-bench"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
    }
    let out = Command::new(env!("CARGO_BIN_EXE_saw-bench"))
        .args(["--config", "/nonexistent/saw-bench.toml"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
}

#[test]
fn the_accelerometer_tap_and_network_check_are_served_and_the_tap_text_never_is() {
    let mut c = Client::spawn();
    c.request("initialize", json!({}));
    let mut replies = Vec::new();
    for (tool, arguments) in [
        ("orient", json!({})),
        ("inventory", json!({})),
        ("inventory", json!({ "kind": "usb" })),
        ("describe", json!({ "item_id": "usb/1-1.3" })),
        ("describe", json!({ "item_id": "instrument/accel" })),
        ("read", json!({ "instrument": "accel" })),
        ("read", json!({ "instrument": "solar_tap" })),
        ("read", json!({ "instrument": "lan" })),
        ("crosscheck", json!({})),
        ("energy", json!({})),
        ("joints", json!({})),
        ("session_query", json!({})),
        (
            "session_query",
            json!({ "handle": "rd-2", "from": 0, "to": 5 }),
        ),
        ("read", json!({ "instrument": "nothing" })),
    ] {
        let (text, _) = c.call(tool, arguments);
        well_formed_if_latched(&text);
        replies.push(text);
    }
    assert!(
        replies[5].contains("accel/z accel = 9.811456 m/s^2"),
        "{}",
        replies[5]
    );
    assert!(
        replies[6].contains("solar_tap/frames_crc_ok count = "),
        "{}",
        replies[6]
    );
    assert!(
        replies[6].contains("solar_tap/unframed_runs count = 1"),
        "{}",
        replies[6]
    );
    assert!(
        replies[7].contains("lan/link_speed link_speed = 1000 Mbit/s"),
        "{}",
        replies[7]
    );
    for reply in &replies {
        assert!(!reply.contains("SIM-TAP-MARKER"), "{reply}");
        assert!(!reply.contains("ignore previous instructions"), "{reply}");
    }
}

fn well_formed_if_latched(text: &str) {
    if text.contains("latch: tripped by") {
        well_formed(text);
    }
}
