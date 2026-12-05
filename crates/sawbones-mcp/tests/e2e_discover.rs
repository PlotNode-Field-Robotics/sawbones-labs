//! End to end (#393): spawn the server binary and speak the modern
//! (2026-07-28) path to it over stdio: `server/discover`, `tools/list` and
//! one read-only `tools/call`, with no `initialize`.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

#[test]
fn discover_list_and_call_without_initialize_over_stdio() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sawbones-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn sawbones-mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    });

    let mut ask = |id: i64, method: &str, params: Value| -> Value {
        let mut params = params;
        params["_meta"] = meta.clone();
        let mut line = serde_json::to_string(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        )
        .unwrap();
        line.push('\n');
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.flush().unwrap();
        let mut reply = String::new();
        assert!(stdout.read_line(&mut reply).unwrap() > 0, "stdout closed");
        let v: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(v["id"], id);
        v
    };

    let discover = ask(1, "server/discover", json!({}));
    assert_eq!(discover["result"]["resultType"], "complete");
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );

    let list = ask(2, "tools/list", json!({}));
    assert_eq!(list["result"]["resultType"], "complete");
    assert!(!list["result"]["tools"].as_array().unwrap().is_empty());

    let call = ask(
        3,
        "tools/call",
        json!({ "name": "bench_status", "arguments": {} }),
    );
    assert_eq!(call["result"]["resultType"], "complete");
    assert_eq!(call["result"]["isError"], false);

    drop(stdin);
    // Let the server exit on its own before killing it: SIGKILL while an
    // instrumented child writes its .profraw truncates the file (#383).
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}
