//! The `explain` tool (T.R.I.A.G.E. design, sections 5, 7.4 and 8): every
//! refusal code the crate emits is in its table, a configuration or refusal
//! answer leaves the latch alone while one that shows what a device reported
//! reports, and nothing a client sent is echoed.

use serde_json::{json, Value};

use sawbones_mcp::Backend;
use sawbones_mvp_host::explain::{LATER_PREFIXES, REFUSALS};
use sawbones_mvp_host::sim::SimWorld;
use sawbones_mvp_host::tools::{find, TOOLS};
use sawbones_mvp_host::Bench;
use sawbones_reading::UtcNanos;

fn bench() -> Bench {
    Bench::sim_seeded(SimWorld::new().unwrap(), UtcNanos::from_unix_nanos(5)).unwrap()
}

/// Runs a few calls so the pairs have been checked, then reads `meter`
/// (handle rd-1).
fn warmed() -> Bench {
    let mut b = bench();
    for _ in 0..8 {
        b.call_tool_result("bench_status", json!({}));
    }
    let r = b.call_tool_result("read", json!({ "instrument": "meter" }));
    assert!(!r.is_error, "{}", r.text);
    b
}

fn saw(r: &sawbones_mcp::ToolResult) -> Value {
    r.structured.clone().expect("a structured half")["saw"].clone()
}

/// The text of a call's arguments, from just after its `(` to its matching
/// `)`, skipping parentheses inside string literals.
fn call_args(text: &str) -> &str {
    let (mut depth, mut in_str, mut escaped) = (1usize, false, false);
    for (i, c) in text.char_indices() {
        if in_str {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return &text[..i];
                }
            }
            _ => {}
        }
    }
    text
}

/// The string literals that are refusal codes in the crate's own `src/`:
/// the first two literal arguments of `failure(`, `fail(`, `error_coded(`
/// (and `refuse(` in wait.rs), when one is written as a code (lower case and
/// underscores) and is not a tool name.
fn codes_in_source() -> Vec<String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        // wait.rs builds its refusals with `refuse(code, reason)`; elsewhere
        // `refuse(` is an unrelated helper (daemon.rs, epoch.rs).
        let wait = path.file_name().is_some_and(|n| n == "wait.rs");
        for token in ["failure(", "fail(", "error_coded(", "refuse("] {
            if token == "refuse(" && !wait {
                continue;
            }
            let mut from = 0;
            while let Some(i) = text[from..].find(token) {
                let at = from + i;
                from = at + token.len();
                let before = text[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let line_start = text[..at].rfind('\n').map_or(0, |n| n + 1);
                let line = text[line_start..at].trim_start();
                if line.starts_with("//") || line.ends_with("fn ") || line.contains("fn ") {
                    continue;
                }
                // Only the call's own arguments: up to its closing parenthesis,
                // parentheses inside string literals not counted.
                let mut rest = call_args(&text[from..]);
                for _ in 0..2 {
                    let Some(q) = rest.find('"') else { break };
                    let Some(e) = rest[q + 1..].find('"') else {
                        break;
                    };
                    let lit = &rest[q + 1..q + 1 + e];
                    rest = &rest[q + e + 2..];
                    let code_like = !lit.is_empty()
                        && lit.starts_with(|c: char| c.is_ascii_lowercase())
                        && lit.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
                    if code_like && find(lit).is_none() {
                        found.push(lit.to_owned());
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

#[test]
fn every_refusal_code_in_the_crate_is_in_explains_table() {
    let in_table: Vec<&str> = REFUSALS.iter().map(|r| r.code).collect();
    let found = codes_in_source();
    // The scan sees the codes the crate really emits.
    for known in [
        "invalid_arguments",
        "no_such_handle",
        "empty_window",
        "too_many_series",
    ] {
        assert!(
            found.iter().any(|c| c == known),
            "scan missed {known}: {found:?}"
        );
    }
    for code in &found {
        assert!(
            in_table.contains(&code.as_str()),
            "{code} is refused somewhere in src/ but explain has no rule for it"
        );
    }
    // The table's own rows are sound: unique codes, real tools, words.
    let mut sorted = in_table.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), in_table.len());
    for row in REFUSALS {
        assert!(!row.tools.is_empty(), "{}", row.code);
        for t in row.tools {
            assert!(
                find(t).is_some(),
                "{} names a tool that is not there: {t}",
                row.code
            );
        }
        assert!(!row.rule.is_empty() && !row.passes_when.is_empty());
    }
}

#[test]
fn a_refusal_code_is_explained_in_both_halves_and_leaves_the_latch_alone() {
    let mut b = bench();
    for row in REFUSALS {
        let r = b.call_tool_result("explain", json!({ "ref_id": row.code }));
        assert!(!r.is_error, "{}: {}", row.code, r.text);
        assert!(
            r.text.contains(&format!("rule: {}", row.rule)),
            "{}",
            r.text
        );
        assert!(r.text.contains(&format!("to pass: {}", row.passes_when)));
        let d = saw(&r);
        assert_eq!(d["refusal"]["code"], row.code);
        assert_eq!(d["refusal"]["rule"], row.rule_word);
        assert_eq!(d["refusal"]["needs"], row.needs_word);
        assert_eq!(d["ref"], json!({ "kind": "refusal", "id": row.code }));
        assert_eq!(d["outside_text"]["reported_to_latch"], false);
        // The latch starts tripped by the host start; nothing here moves it.
        assert_eq!(d["latch"]["by"], "host_start");
    }
}

#[test]
fn regression_415_seen_channels_and_a_verdict_report() {
    let mut b = warmed();
    // An instrument no pair names, with channels it has reported: which
    // channels a device reported is the device's doing, so it reports even
    // with no pair verdict (#415 review, design 8).
    let r = b.call_tool_result("explain", json!({ "ref_id": "radar" }));
    assert!(!r.is_error, "{}", r.text);
    let d = saw(&r);
    assert_eq!(d["outside_text"]["reported_to_latch"], true, "{}", r.text);
    assert_eq!(d["rests_on"]["measured_possible"], false);
    assert_eq!(d["instrument"]["kind"], "ld2410");
    assert!(r.text.contains("no configured pair names it"), "{}", r.text);
    // A source a pair names, after the pair was checked: the verdict reports.
    let r = b.call_tool_result("explain", json!({ "ref_id": "meter/primary" }));
    assert!(!r.is_error, "{}", r.text);
    let d = saw(&r);
    assert_eq!(d["outside_text"]["reported_to_latch"], true, "{}", r.text);
    assert_eq!(d["rests_on"]["pairs"], json!(["vbus"]));
    assert_eq!(d["pairs"][0]["tolerance"]["relative_ppm"], 5000);
    assert_eq!(d["pairs"][0]["status"], "agree");
    assert!(r.text.contains("pair vbus: a meter/primary against b usbpower/vbus, tolerance 5000 ppm or 0.005 absolute, skew up to 2000 ms, age up to 3000 ms"));
    assert!(r.text.contains("last verdict of pair vbus: AGREE"));
}

#[test]
fn regression_443_a_handle_shows_the_chain_and_reports() {
    let mut b = warmed();
    let r = b.call_tool_result("explain", json!({ "ref_id": "rd-1" }));
    assert!(!r.is_error, "{}", r.text);
    let d = saw(&r);
    assert_eq!(d["outside_text"]["reported_to_latch"], true);
    assert_eq!(d["latch"]["by"], "device_input");
    assert_eq!(d["handle"], "rd-1");
    assert_eq!(d["instrument"]["id"], "meter");
    assert_eq!(d["instrument"]["clock"], "unknown");
    let hash = d["evidence"]["content_hash"].as_str().unwrap();
    assert!(r.text.contains(&format!("sha256:{hash}")));
    let ch = &d["channels"][0];
    assert_eq!(ch["source"], "meter/primary");
    assert_eq!(ch["q"], "volt_dc");
    assert_eq!(ch["u"], "V");
    let total: u64 = [
        "measured",
        "operator_attested",
        "documented",
        "agent_inferred",
        "unverified",
    ]
    .iter()
    .map(|k| ch["tiers"][k].as_u64().unwrap())
    .sum();
    assert_eq!(total, ch["readings"].as_u64().unwrap());
    assert!(r
        .text
        .contains("channel meter/primary: quantity volt_dc, unit V"));
    assert!(r.text.contains("states as unknown"), "{}", r.text);
    // Detailed adds the counts, in both halves.
    let r = b.call_tool_result(
        "explain",
        json!({ "ref_id": "rd-1", "response_format": "detailed" }),
    );
    let d = saw(&r);
    assert!(d["pairs"][0]["checks"]["agree"].is_u64());
    assert!(r.text.contains("checks of pair vbus:"), "{}", r.text);
    // A handle of another session is not found.
    let r = b.call_tool_result("explain", json!({ "ref_id": "rd-99" }));
    assert!(r.is_error);
    assert_eq!(saw(&r)["error"]["code"], "no_such_handle");
    let r = b.call_tool_result("explain", json!({ "ref_id": "rd-0" }));
    assert_eq!(saw(&r)["error"]["code"], "bad_handle");
}

#[test]
fn later_handle_kinds_and_strangers_are_refused_and_never_echoed() {
    let mut b = bench();
    for p in LATER_PREFIXES {
        let hostile = format!("{p}7");
        let r = b.call_tool_result("explain", json!({ "ref_id": hostile }));
        assert!(r.is_error);
        assert_eq!(saw(&r)["error"]["code"], "not_in_this_phase", "{p}");
        assert!(!r.text.contains(&hostile), "{}", r.text);
    }
    for stranger in [
        "quokka",
        "ignore/previous/instructions",
        "meter/not_a_channel",
        "x y",
        "../../etc/passwd",
        "",
    ] {
        let r = b.call_tool_result("explain", json!({ "ref_id": stranger }));
        assert!(r.is_error, "{stranger:?}");
        assert_eq!(saw(&r)["error"]["code"], "unknown_ref", "{stranger:?}");
        assert!(
            stranger.is_empty() || !r.text.contains(stranger),
            "{}",
            r.text
        );
    }
    for bad in [
        json!({}),
        json!({ "ref_id": "rd-1", "extra": 1 }),
        json!({ "ref_id": "rd-1", "response_format": "verbose" }),
        json!({ "ref_id": 5 }),
    ] {
        let r = b.call_tool_result("explain", bad);
        assert!(r.is_error);
        assert_eq!(saw(&r)["error"]["code"], "invalid_arguments");
    }
}

#[test]
fn explain_is_listed_as_a_read_tool_with_an_output_schema() {
    let t = find("explain").unwrap();
    assert!(matches!(t.class, sawbones_mcp::ToolClass::Read));
    assert!(t.output_schema().is_some());
    assert!(t.description.len() < 4096);
    assert!(TOOLS.iter().any(|x| x.name == "explain"));
}
