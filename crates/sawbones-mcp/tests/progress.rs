//! Progress notifications (MCP `notifications/progress`): sent only when the
//! request carries a `params._meta.progressToken` (a string or an integer),
//! in order, before the reply, and holding nothing but the token, numbers
//! and the host's own message.

use serde_json::{json, Value};

use sawbones_mcp::{serve, Backend, Progress, Server, ToolResult};

/// A backend whose one tool reports progress twice.
struct Slow;

impl Backend for Slow {
    fn server_name(&self) -> &'static str {
        "slow"
    }
    fn instructions(&self) -> &'static str {
        "test"
    }
    fn tools_list(&self) -> Value {
        json!({ "tools": [] })
    }
    fn has_tool(&self, name: &str) -> bool {
        name == "slow"
    }
    fn call_tool(&mut self, _name: &str, _arguments: Value) -> (String, bool) {
        ("done".to_owned(), false)
    }
    fn call_tool_progress(
        &mut self,
        name: &str,
        arguments: Value,
        progress: Option<&mut dyn FnMut(Progress)>,
    ) -> ToolResult {
        if let Some(p) = progress {
            for i in 1..=2 {
                p(Progress {
                    progress: i * 1000,
                    total: 2000,
                    message: format!("step {i}"),
                });
            }
        }
        let (text, is_error) = self.call_tool(name, arguments);
        ToolResult::text_only(text, is_error)
    }
}

fn call(meta: Option<Value>) -> String {
    let mut params = json!({ "name": "slow", "arguments": {} });
    if let Some(m) = meta {
        params["_meta"] = m;
    }
    json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": params }).to_string()
}

fn server() -> Server<Slow> {
    let mut s = Server::with_backend(Slow);
    s.handle(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        .unwrap();
    s
}

#[test]
fn a_token_gets_notifications_in_order_and_then_the_reply() {
    for token in [json!("abc"), json!(42)] {
        let mut s = server();
        let mut notes = Vec::new();
        let reply = s
            .handle_with(
                call(Some(json!({ "progressToken": token }))).as_bytes(),
                &mut |l| notes.push(l),
            )
            .unwrap();
        assert_eq!(notes.len(), 2);
        let first: Value = serde_json::from_str(&notes[0]).unwrap();
        assert_eq!(
            first,
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": { "progressToken": token, "progress": 1000, "total": 2000, "message": "step 1" },
            })
        );
        let second: Value = serde_json::from_str(&notes[1]).unwrap();
        assert_eq!(second["params"]["progress"], 2000);
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["id"], 5);
        assert_eq!(reply["result"]["content"][0]["text"], "done");
    }
}

#[test]
fn no_token_or_a_token_of_another_type_gets_none() {
    for meta in [
        None,
        Some(json!({})),
        Some(json!({ "progressToken": null })),
        Some(json!({ "progressToken": 1.5 })),
        Some(json!({ "progressToken": [1] })),
        Some(json!({ "other": "abc" })),
    ] {
        let mut s = server();
        let mut notes = Vec::new();
        let reply = s.handle_with(call(meta).as_bytes(), &mut |l| notes.push(l));
        assert!(notes.is_empty(), "{notes:?}");
        assert!(reply.unwrap().contains("done"));
    }
    // `handle` drops them too.
    let mut s = server();
    let reply = s
        .handle(call(Some(json!({ "progressToken": "t" }))).as_bytes())
        .unwrap();
    assert!(reply.contains("done"));
}

#[test]
fn the_modern_path_sends_them_too() {
    let mut s = Server::with_backend(Slow);
    let req = json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": {
            "name": "slow", "arguments": {},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "progressToken": "m",
            },
        },
    });
    let mut notes = Vec::new();
    let reply = s
        .handle_with(req.to_string().as_bytes(), &mut |l| notes.push(l))
        .unwrap();
    assert_eq!(notes.len(), 2);
    assert!(reply.contains("\"resultType\":\"complete\""), "{reply}");
}

#[test]
fn serve_writes_notification_lines_before_the_reply() {
    let mut s = server();
    let input = format!("{}\n", call(Some(json!({ "progressToken": "w" }))));
    let mut out: Vec<u8> = Vec::new();
    serve(&mut s, input.as_bytes(), &mut out).unwrap();
    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["method"], "notifications/progress");
    assert_eq!(lines[1]["method"], "notifications/progress");
    assert_eq!(lines[2]["id"], 5);
}
