//! The modern (MCP 2026-07-28) request path (#393): `server/discover`, and
//! `tools/list` and `tools/call` served without `initialize`. The discover
//! result is pinned in `tests/golden/discover.json`. Rewrite it with
//! `SAWBONES_BLESS=1 cargo test -p sawbones-mcp --test discover` and review
//! the diff.

use serde_json::{json, Value};

use sawbones_mcp::sim::SimBench;
use sawbones_mcp::Server;

const META: &str = "io.modelcontextprotocol/protocolVersion";
const CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
const INFO: &str = "io.modelcontextprotocol/serverInfo";

fn check(file: &str, got: &Value) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(file);
    let mut text = serde_json::to_string_pretty(got).unwrap();
    text.push('\n');
    if std::env::var_os("SAWBONES_BLESS").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    let want = std::fs::read_to_string(&path).expect("golden file; bless it");
    assert_eq!(text, want, "{file} changed: review, then bless");
}

fn server() -> Server {
    Server::new(SimBench::standard().unwrap())
}

fn send(server: &mut Server, message: &Value) -> Value {
    let line = serde_json::to_vec(message).unwrap();
    let reply = server.handle(&line).expect("a reply");
    serde_json::from_str(&reply).unwrap()
}

fn modern(method: &str, params: Value) -> Value {
    let mut params = params;
    params["_meta"] = json!({ META: "2026-07-28", CAPS: {} });
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

#[test]
fn discover_is_pinned_and_needs_no_initialize() {
    let mut s = server();
    let reply = send(&mut s, &modern("server/discover", json!({})));
    check("discover.json", &reply["result"]);
    assert_eq!(reply["result"], sawbones_mcp::discover_result());
    assert_eq!(reply["result"]["resultType"], "complete");
    assert_eq!(reply["result"]["supportedVersions"], json!(["2026-07-28"]));
}

#[test]
fn regression_399_discover_without_meta_is_invalid_params() {
    let mut s = server();
    for params in [None, Some(json!({}))] {
        let mut message = json!({ "jsonrpc": "2.0", "id": 7, "method": "server/discover" });
        if let Some(p) = params {
            message["params"] = p;
        }
        let reply = send(&mut s, &message);
        assert_eq!(reply["error"]["code"], -32602);
        assert_eq!(reply["id"], 7);
    }
}

#[test]
fn regression_399_discover_without_protocol_version_is_invalid_params() {
    let mut s = server();
    let reply = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": "abc", "method": "server/discover",
                 "params": { "_meta": {
                     "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "1" },
                     CAPS: {} } } }),
    );
    assert_eq!(reply["error"]["code"], -32602);
    assert_eq!(reply["id"], "abc");
}

#[test]
fn regression_399_modern_request_without_client_capabilities_is_invalid_params() {
    let mut s = server();
    for (id, method) in [(5, "server/discover"), (6, "tools/list")] {
        for meta in [
            json!({ META: "2026-07-28" }),
            json!({ META: "2026-07-28", CAPS: null }),
            json!({ META: "2026-07-28", CAPS: "x" }),
        ] {
            let reply = send(
                &mut s,
                &json!({ "jsonrpc": "2.0", "id": id, "method": method,
                         "params": { "_meta": meta } }),
            );
            assert_eq!(reply["error"]["code"], -32602, "{method}");
            assert_eq!(reply["id"], id);
        }
    }
}

#[test]
fn regression_399_unsupported_version_is_reported_before_missing_capabilities() {
    let mut s = server();
    let reply = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list",
                 "params": { "_meta": { META: "2025-11-25" } } }),
    );
    assert_eq!(reply["error"]["code"], -32022);
    assert_eq!(reply["id"], 9);
}

#[test]
fn modern_tools_list_is_the_legacy_list_plus_the_modern_fields() {
    let mut modern_server = server();
    let reply = send(&mut modern_server, &modern("tools/list", json!({})));
    let result = &reply["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], sawbones_mcp::MODERN_TTL_MS);
    assert_eq!(result["cacheScope"], "public");
    assert_eq!(result["_meta"][INFO]["name"], "sawbones-mcp");

    let mut legacy = server();
    send(
        &mut legacy,
        &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {} }),
    );
    let old = send(
        &mut legacy,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    );
    assert_eq!(result["tools"], old["result"]["tools"]);
}

#[test]
fn modern_tools_call_needs_no_initialize() {
    let mut s = server();
    let reply = send(
        &mut s,
        &modern(
            "tools/call",
            json!({ "name": "bench_status", "arguments": {} }),
        ),
    );
    let result = &reply["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["type"], "text");
    assert_eq!(result["_meta"][INFO]["name"], "sawbones-mcp");
    // The argument checks are the legacy ones.
    let unknown = send(&mut s, &modern("tools/call", json!({ "name": "nope" })));
    assert_eq!(unknown["error"]["code"], -32602);
    assert_eq!(unknown["error"]["message"], "unknown tool");
    let bad = send(
        &mut s,
        &modern(
            "tools/call",
            json!({ "name": "bench_status", "arguments": 3 }),
        ),
    );
    assert_eq!(bad["error"]["code"], -32602);
}

#[test]
fn the_modern_path_does_not_initialize_the_server() {
    let mut s = server();
    send(&mut s, &modern("tools/list", json!({})));
    let legacy = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    );
    assert_eq!(legacy["error"]["code"], -32002);
}

#[test]
fn an_unsupported_version_gets_32022_with_data() {
    let mut s = server();
    for method in ["server/discover", "tools/list", "tools/call"] {
        let reply = send(
            &mut s,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": method,
                     "params": { "_meta": { META: "2025-11-25" } } }),
        );
        assert_eq!(reply["error"]["code"], -32022, "{method}");
        assert_eq!(reply["error"]["message"], "Unsupported protocol version");
        assert_eq!(
            reply["error"]["data"],
            json!({ "supported": ["2026-07-28"], "requested": "2025-11-25" })
        );
    }
}

#[test]
fn a_long_requested_version_is_capped_before_it_is_echoed() {
    let mut s = server();
    // Multi-byte characters: the cut is on a character boundary.
    let long = "é".repeat(10_000);
    let reply = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover",
                 "params": { "_meta": { META: long } } }),
    );
    assert_eq!(reply["error"]["code"], -32022);
    let requested = reply["error"]["data"]["requested"].as_str().unwrap();
    assert_eq!(requested.chars().count(), 64);
    assert!(requested.chars().all(|c| c == 'é'));
}

#[test]
fn a_version_that_is_not_a_string_is_unsupported_and_echoed_as_empty() {
    let mut s = server();
    for bad in [json!(20260728), json!(null), json!({ "a": 1 }), json!([1])] {
        let reply = send(
            &mut s,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list",
                     "params": { "_meta": { META: bad } } }),
        );
        assert_eq!(reply["error"]["code"], -32022, "{bad}");
        assert_eq!(
            reply["error"]["data"],
            json!({ "supported": ["2026-07-28"], "requested": "" })
        );
    }
}

#[test]
fn other_methods_are_not_found_on_the_modern_path() {
    let mut s = server();
    for method in ["ping", "initialize", "resources/list"] {
        let reply = send(&mut s, &modern(method, json!({})));
        assert_eq!(reply["error"]["code"], -32601, "{method}");
    }
}

#[test]
fn the_legacy_path_is_unchanged() {
    let mut s = server();
    let early = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    );
    assert_eq!(early["error"]["code"], -32002);
    let ping = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
    );
    assert_eq!(ping["result"], json!({}));
    let init = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "initialize", "params": {} }),
    );
    assert_eq!(
        init["result"],
        sawbones_mcp::initialize_result(sawbones_mcp::PROTOCOL_VERSIONS[0])
    );
    let list = send(
        &mut s,
        &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" }),
    );
    assert!(list["result"].get("resultType").is_none());
    assert!(list["result"].get("ttlMs").is_none());
}

#[test]
fn a_notification_with_modern_meta_gets_no_reply() {
    let mut s = server();
    let message = json!({ "jsonrpc": "2.0", "method": "tools/list",
                          "params": { "_meta": { META: "2026-07-28", CAPS: {} } } });
    assert!(s.handle(&serde_json::to_vec(&message).unwrap()).is_none());
}
