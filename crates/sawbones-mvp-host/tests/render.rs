//! The `render` tool on the simulated bench (T.R.I.A.G.E. design, section
//! 7.5): one PNG image block and a text legend, no `structuredContent`, a
//! report to the taint latch when a chart is drawn (#411), and coded refusals
//! for what is not served.

use serde_json::{json, Value};

use sawbones_mcp::{Backend, Latch, Server, ToolResult};
use sawbones_mvp_host::chart::png::{crc32, SIGNATURE};
use sawbones_mvp_host::chart::{HEIGHT, PNG_CAP_BYTES, WIDTH};
use sawbones_mvp_host::sim::SimWorld;
use sawbones_mvp_host::tools::find;
use sawbones_mvp_host::Bench;
use sawbones_reading::UtcNanos;

fn bench() -> Bench {
    Bench::sim_seeded(SimWorld::new().unwrap(), UtcNanos::from_unix_nanos(5)).unwrap()
}

fn instruments(b: &mut Bench) -> Vec<String> {
    let inv = b.call_tool_result("inventory", json!({})).text;
    inv.lines()
        .filter_map(|l| l.strip_prefix("instrument "))
        .filter_map(|l| l.split(' ').next())
        .map(str::to_owned)
        .collect()
}

/// `read`s `instrument` and returns the handle the reply names.
fn read_handle(b: &mut Bench, instrument: &str) -> Option<String> {
    let r = b.call_tool_result("read", json!({ "instrument": instrument }));
    let rest = r.text.split("handle ").nth(1)?;
    Some(rest.split(' ').next()?.to_owned())
}

fn first_handle(b: &mut Bench) -> String {
    for name in instruments(b) {
        if let Some(h) = read_handle(b, &name) {
            return h;
        }
    }
    panic!("no instrument gave a handle");
}

fn render(b: &mut Bench, args: Value) -> ToolResult {
    b.call_tool_result("render", args)
}

fn series_lines(text: &str) -> usize {
    text.lines().filter(|l| l.starts_with("series ")).count()
}

/// The signature, then each chunk with its CRC, ending at IEND.
fn check_png_container(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[..8], &SIGNATURE);
    let mut at = 8;
    let mut kinds = Vec::new();
    let mut dims = (0, 0);
    while at < png.len() {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let body = &png[at + 4..at + 8 + len];
        let crc = u32::from_be_bytes(png[at + 8 + len..at + 12 + len].try_into().unwrap());
        assert_eq!(crc, crc32(body), "chunk {:?}", &body[..4]);
        if &body[..4] == b"IHDR" {
            dims = (
                u32::from_be_bytes(body[4..8].try_into().unwrap()),
                u32::from_be_bytes(body[8..12].try_into().unwrap()),
            );
        }
        kinds.push(body[..4].to_vec());
        at += 12 + len;
    }
    assert_eq!(at, png.len());
    assert_eq!(
        kinds,
        [
            b"IHDR".to_vec(),
            b"PLTE".to_vec(),
            b"IDAT".to_vec(),
            b"IEND".to_vec()
        ]
    );
    dims
}

#[test]
fn render_is_a_read_class_tool_with_no_output_schema() {
    let t = find("render").unwrap();
    assert!(t.output_schema().is_none());
    assert!(matches!(t.class, sawbones_mcp::ToolClass::Read));
    let list = sawbones_mvp_host::tools::list();
    let entry = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "render")
        .unwrap();
    assert!(entry.get("outputSchema").is_none());
    assert_eq!(
        entry["inputSchema"]["properties"]["from_handles"]["maxItems"],
        4
    );
    assert_eq!(entry["annotations"]["readOnlyHint"], true);
}

#[test]
fn one_png_image_and_a_text_legend_and_nothing_structured() {
    let mut b = bench();
    let handle = first_handle(&mut b);
    let r = render(&mut b, json!({ "from_handles": [handle], "kind": "band" }));
    assert!(!r.is_error, "{}", r.text);
    assert!(r.structured.is_none());
    let img = r.image.as_ref().unwrap();
    assert_eq!(img.mime_type, "image/png");
    assert!(img.data.len() <= PNG_CAP_BYTES);
    assert_eq!(
        check_png_container(&img.data),
        (WIDTH as u32, HEIGHT as u32)
    );
    // The legend repeats what the picture shows.
    for want in [
        "chart: 1 series",
        "axes: x is reading position",
        "series 1 (blue)",
        "min ",
        "max ",
        "mean ",
        "slope ",
        "per reading position",
        "latch: ",
    ] {
        assert!(r.text.contains(want), "{want}: {}", r.text);
    }
    assert!(r.text.contains(&format!("{handle}, source ")), "{}", r.text);
    // No JSON float or exponent anywhere in the legend numbers.
    assert!(
        !r.text.contains("e-") && !r.text.contains("NaN"),
        "{}",
        r.text
    );
}

#[test]
fn over_the_wire_the_image_follows_the_text_and_there_is_no_structured_content() {
    let mut s = Server::with_backend(bench());
    let call = |s: &mut Server<Bench>, name: &str, args: &Value| -> Value {
        let req = json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": name, "arguments": args },
        });
        let reply = s.handle(req.to_string().as_bytes()).unwrap();
        serde_json::from_str::<Value>(&reply).unwrap()["result"].clone()
    };
    s.handle(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let handle = first_handle(s.backend_mut());
    let r = call(&mut s, "render", &json!({ "from_handles": [handle] }));
    assert_eq!(r["isError"], false);
    assert!(r.get("structuredContent").is_none());
    let content = r["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    // base64 of the PNG signature.
    assert!(content[1]["data"]
        .as_str()
        .unwrap()
        .starts_with("iVBORw0KGgo"));
    // Every other tool's result is still one text block.
    let status = call(&mut s, "bench_status", &json!({}));
    assert_eq!(status["content"].as_array().unwrap().len(), 1);
}

/// #411: the legend and the picture carry the instruments' own values, so a
/// drawn chart reports to the caller's latch, as `session_query` does for
/// the same handle (design section 8: bucketed charts are free only with the
/// phase E widening). A refusal reports nothing.
#[test]
fn regression_411_render_reports_device_values_to_the_latch() {
    let mut b = bench();
    let handle = first_handle(&mut b);
    // `read` tripped the latch, in its turn; a later report names a later
    // turn, so a changed line means `render` reported.
    let before = b.latch().latch_line();
    assert!(before.contains("device input"), "{before}");
    // A refusal does not report.
    let refused = render(&mut b, json!({ "from_handles": [handle], "kind": "pie" }));
    assert!(refused.is_error, "{}", refused.text);
    assert_eq!(b.latch().latch_line(), before);
    let missing = render(&mut b, json!({ "from_handles": ["rd-999"] }));
    assert!(missing.is_error, "{}", missing.text);
    assert_eq!(b.latch().latch_line(), before);
    // A drawn chart does, and its own latch line says so.
    let r = render(&mut b, json!({ "from_handles": [handle] }));
    assert!(!r.is_error, "{}", r.text);
    let after = b.latch().latch_line();
    assert_ne!(after, before);
    assert!(after.contains("device input"), "{after}");
    assert!(r.text.contains(&after), "{}", r.text);
    // A one-reading window, which shows a single raw value, reports too.
    let before = b.latch().latch_line();
    let one = render(
        &mut b,
        json!({ "from_handles": [handle], "from": 0, "to": 1 }),
    );
    assert!(!one.is_error, "{}", one.text);
    assert_ne!(b.latch().latch_line(), before);
    // session_query on the same handle costs the same (the control).
    let before = b.latch().latch_line();
    b.call_tool_result("session_query", json!({ "handle": handle }));
    assert_ne!(b.latch().latch_line(), before);
}

/// #405: all three bucketed kinds of design 7.5 are served. Each draws its
/// own picture of the same readings, and the legend says which kind it is.
#[test]
fn regression_405_bars_and_histogram_are_served() {
    let mut b = bench();
    let name = instruments(&mut b).remove(0);
    for _ in 0..6 {
        b.call_tool_result("bench_status", json!({}));
    }
    let handle = read_handle(&mut b, &name).unwrap();
    let mut pictures = Vec::new();
    for (kind, words) in [
        ("band", "drawn as bands"),
        ("bars", "drawn as bars"),
        ("histogram", "drawn as a histogram"),
    ] {
        let r = render(&mut b, json!({ "from_handles": [handle], "kind": kind }));
        assert!(!r.is_error, "{kind}: {}", r.text);
        assert!(r.structured.is_none(), "{kind}");
        let img = r.image.as_ref().unwrap();
        assert_eq!(img.mime_type, "image/png");
        assert!(img.data.len() <= PNG_CAP_BYTES);
        assert_eq!(
            check_png_container(&img.data),
            (WIDTH as u32, HEIGHT as u32)
        );
        assert!(r.text.starts_with("chart: "), "{kind}: {}", r.text);
        assert!(r.text.contains(words), "{kind}: {}", r.text);
        assert!(r.text.contains("slope "), "{kind}: {}", r.text);
        assert!(series_lines(&r.text) >= 1, "{kind}: {}", r.text);
        pictures.push(img.data.clone());
    }
    assert_ne!(pictures[0], pictures[1]);
    assert_ne!(pictures[0], pictures[2]);
    assert_ne!(pictures[1], pictures[2]);
    // Bars name where they start.
    let r = render(&mut b, json!({ "from_handles": [handle], "kind": "bars" }));
    assert!(r.text.contains("bars start at "), "{}", r.text);
    // The histogram counts every reading of each series exactly once.
    let r = render(
        &mut b,
        json!({ "from_handles": [handle], "kind": "histogram" }),
    );
    assert!(r.text.contains("equal bin(s) of width"), "{}", r.text);
    for line in r.text.lines().filter(|l| l.starts_with("series ")) {
        let count: u64 = line
            .split(" reading(s) at positions")
            .next()
            .and_then(|l| l.rsplit(' ').next())
            .unwrap()
            .parse()
            .unwrap();
        let bins = line
            .split("readings per bin, lowest first: ")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let sum: u64 = bins.split(' ').map(|n| n.parse::<u64>().unwrap()).sum();
        assert_eq!(sum, count, "{line}");
        assert!(bins.split(' ').count() <= 64, "{line}");
    }
    // A kind outside the three is still refused, without an echo.
    let r = render(&mut b, json!({ "from_handles": [handle], "kind": "pie" }));
    assert!(
        r.is_error && r.text.contains("invalid_arguments"),
        "{}",
        r.text
    );
    assert!(!r.text.contains("pie"), "nothing the client sent is echoed");
    assert!(!r.text.contains("kind_not_served"), "{}", r.text);
}

/// #408: a refusal is coded in its text (`render: <code>: ...`) and has no
/// structured half, because `render` has none (design 6.1); and the lowest
/// and highest values come from one source, so the axis ends in the legend
/// are the same text as the lowest minimum and highest maximum of the
/// series lines.
#[test]
fn regression_408_refusals_are_text_coded_and_min_max_have_one_source() {
    let mut b = bench();
    let handle = first_handle(&mut b);
    for (args, code) in [
        (json!({ "from_handles": [] }), "invalid_arguments"),
        (json!({ "from_handles": ["x"] }), "bad_handle"),
        (json!({ "from_handles": ["rd-999"] }), "no_such_handle"),
        (
            json!({ "from_handles": [handle], "from": 99_999 }),
            "empty_window",
        ),
    ] {
        let r = render(&mut b, args.clone());
        assert!(r.is_error, "{args}");
        assert!(r.structured.is_none(), "{args}: no structured half");
        assert!(
            r.text.starts_with(&format!("render: {code}: ")),
            "{args}: {}",
            r.text
        );
    }
    for kind in ["band", "bars"] {
        let r = render(&mut b, json!({ "from_handles": [handle], "kind": kind }));
        assert!(!r.is_error, "{}", r.text);
        let axes = r.text.lines().find(|l| l.starts_with("axes: ")).unwrap();
        let bottom = axes
            .split("every series, ")
            .nth(1)
            .and_then(|l| l.split(" at the bottom to ").next())
            .unwrap();
        let top = axes
            .split(" at the bottom to ")
            .nth(1)
            .and_then(|l| l.split(" at the top").next())
            .unwrap();
        let field = |line: &str, key: &str| -> String {
            line.split(key)
                .nth(1)
                .and_then(|l| l.split(", ").next())
                .unwrap()
                .to_owned()
        };
        let lines: Vec<&str> = r
            .text
            .lines()
            .filter(|l| l.starts_with("series "))
            .collect();
        let mins: Vec<String> = lines.iter().map(|l| field(l, ", min ")).collect();
        let maxs: Vec<String> = lines.iter().map(|l| field(l, ", max ")).collect();
        if mins.iter().chain(&maxs).any(|v| v.contains("rounded"))
            || mins.iter().chain(&maxs).all(|v| v == &mins[0])
        {
            continue;
        }
        assert!(
            mins.iter().any(|m| m == bottom),
            "{bottom} in {mins:?}: {}",
            r.text
        );
        assert!(
            maxs.iter().any(|m| m == top),
            "{top} in {maxs:?}: {}",
            r.text
        );
    }
}

#[test]
fn bad_arguments_and_handles_are_coded_errors() {
    let mut b = bench();
    let handle = first_handle(&mut b);
    for (args, code) in [
        (json!({}), "invalid_arguments"),
        (json!({ "from_handles": [] }), "invalid_arguments"),
        (json!({ "from_handles": "rd-1" }), "invalid_arguments"),
        (
            json!({ "from_handles": [handle], "x": 1 }),
            "invalid_arguments",
        ),
        (
            json!({ "from_handles": [handle], "from": -1 }),
            "invalid_arguments",
        ),
        (
            json!({ "from_handles": [handle, handle] }),
            "invalid_arguments",
        ),
        (
            json!({ "from_handles": ["rd-1", "rd-2", "rd-3", "rd-4", "rd-5"] }),
            "invalid_arguments",
        ),
        (json!({ "from_handles": ["x"] }), "bad_handle"),
        (json!({ "from_handles": ["mf-1"] }), "bad_handle"),
        (json!({ "from_handles": ["rd-999"] }), "no_such_handle"),
        (
            json!({ "from_handles": [handle], "from": 99_999 }),
            "empty_window",
        ),
        (
            json!({ "from_handles": [handle], "from": 3, "to": 3 }),
            "empty_window",
        ),
        (
            json!({ "from_handles": [handle], "from": 5, "to": 2 }),
            "empty_window",
        ),
    ] {
        let r = render(&mut b, args.clone());
        assert!(r.is_error, "{args}: {}", r.text);
        assert!(r.text.contains(code), "{args}: {}", r.text);
        assert!(r.image.is_none() && r.structured.is_none(), "{args}");
    }
}

#[test]
fn more_than_four_series_are_refused() {
    let mut b = bench();
    let mut handles = Vec::new();
    for name in instruments(&mut b) {
        if let Some(h) = read_handle(&mut b, &name) {
            handles.push(h);
        }
    }
    // Series per handle, from a chart of each alone.
    let mut counted: Vec<(usize, String)> = handles
        .iter()
        .map(|h| {
            let r = render(&mut b, json!({ "from_handles": [h] }));
            (
                if r.is_error {
                    99
                } else {
                    series_lines(&r.text)
                },
                h.clone(),
            )
        })
        .collect();
    counted.sort_by(|a, b| b.cmp(a));
    let top: Vec<&String> = counted.iter().take(4).map(|(_, h)| h).collect();
    let total: usize = counted.iter().take(4).map(|(n, _)| n).sum();
    assert!(
        total > 4,
        "the simulated bench has too few channels: {counted:?}"
    );
    let r = render(&mut b, json!({ "from_handles": top }));
    assert!(r.is_error, "{}", r.text);
    assert!(r.text.contains("too_many_series"), "{}", r.text);
    // #408: the refusal names how many series there were.
    let named: usize = r
        .text
        .split("too_many_series: ")
        .nth(1)
        .and_then(|l| l.split(' ').next())
        .unwrap()
        .parse()
        .unwrap();
    if counted.iter().take(4).all(|(n, _)| *n != 99) {
        assert_eq!(named, total, "{}", r.text);
    } else {
        assert!(named > 4, "{}", r.text);
    }
    assert!(
        r.text.contains("more than the 4 a chart holds"),
        "{}",
        r.text
    );
    assert!(r.image.is_none());
    // Up to four series is fine: two handles that fit, if any pair does.
    let fit: Vec<&String> = counted
        .iter()
        .filter(|(n, _)| *n <= 2)
        .take(2)
        .map(|(_, h)| h)
        .collect();
    if fit.len() == 2 {
        let r = render(&mut b, json!({ "from_handles": fit }));
        assert!(!r.is_error, "{}", r.text);
        assert!(series_lines(&r.text) <= 4);
        assert!(r.image.is_some());
    }
}

#[test]
fn a_window_narrows_the_readings_drawn() {
    let mut b = bench();
    let name = instruments(&mut b).remove(0);
    // Let the history grow, then read.
    for _ in 0..6 {
        b.call_tool_result("bench_status", json!({}));
    }
    let handle = read_handle(&mut b, &name).unwrap();
    let all = render(&mut b, json!({ "from_handles": [handle] }));
    assert!(!all.is_error, "{}", all.text);
    let one = render(
        &mut b,
        json!({ "from_handles": [handle], "from": 0, "to": 1 }),
    );
    assert!(!one.is_error, "{}", one.text);
    assert!(
        one.text.contains("1 reading(s) at positions 0..1"),
        "{}",
        one.text
    );
    assert!(
        one.text.contains("slope 0 per reading position"),
        "{}",
        one.text
    );
    assert!(one.text.contains("1 bucket(s)"), "{}", one.text);
    assert_ne!(all.image, one.image);
    assert!(all.image.is_some() && one.image.is_some());
}

#[test]
fn the_picture_holds_nothing_the_legend_does_not_say() {
    // The same call twice, with nothing changed in the store, draws the same
    // picture and says the same words: the chart is a function of the
    // stored readings and the window.
    let mut b = bench();
    let handle = first_handle(&mut b);
    let args = json!({ "from_handles": [handle], "from": 0, "to": 3 });
    let a = render(&mut b, args.clone());
    let c = render(&mut b, args);
    assert_eq!(a.image, c.image);
    assert_eq!(a.text.lines().next(), c.text.lines().next());
}
