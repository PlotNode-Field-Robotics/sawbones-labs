//! The exact bytes that are signed, and the words on the prompt.

use crate::counter::Counter;
use crate::request::Request;

/// First line of every signed statement. A signature made for anything
/// else cannot be taken for one of these.
pub const DOMAIN: &str = "sawbones-approval/1";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// The bytes the key signs: one fixed layout, one line per field, a line
/// feed after each, lower-case hex. The daemon's verifier rebuilds it from
/// its own copy of the request and the counter and compares byte for byte.
#[must_use]
pub fn statement(req: &Request, counter: Counter) -> Vec<u8> {
    let mut s = String::new();
    s.push_str(DOMAIN);
    s.push('\n');
    s.push_str(&format!("kind: {}\n", req.kind.wire_name()));
    s.push_str(&format!("bench: {}\n", req.bench_id));
    s.push_str(&format!("request: {}\n", req.request_id));
    s.push_str(&format!("digest: {}\n", hex(&req.digest)));
    s.push_str(&format!(
        "power: {}\n",
        req.power.map_or("-", |p| p.as_str())
    ));
    s.push_str(&format!("mark: {}\n", req.mark.map_or("-", |m| m.as_str())));
    s.push_str(&format!("counter: {}\n", counter.get()));
    s.push_str(&format!("life_ms: {}\n", req.life_ms));
    s.into_bytes()
}

/// The reason line for the system prompt. It is built from the kind's fixed
/// title, the power line and mark (closed words, from the daemon's request)
/// and the first eight hex digits of the digest. Nothing the agent wrote can
/// reach it: there is no such field in a [`Request`].
#[must_use]
pub fn reason_line(req: &Request) -> String {
    let mut s = String::from(req.kind.title());
    if let (Some(p), Some(m)) = (req.power, req.mark) {
        s.push_str(&format!(" POWER {} MARK {}", p.as_str(), m.as_str()));
    }
    s.push_str(&format!(" REF {} 120S", &hex(&req.digest)[..8]));
    s.to_ascii_uppercase()
}
