//! The committed synthetic fixtures: that they match their generators byte
//! for byte, that they read back, and that the whole analysis runs on them.
//!
//! To regenerate after a deliberate change to a generator in
//! `src/synthetic.rs`, run the tests once with
//! `SAWBONES_REGENERATE_FIXTURES=1` and commit the result. Only synthetic
//! captures ever go in this directory; see `tests/fixtures/README.md`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sawbones_instrument::{ManualClock, ScriptedLink, Step};
use sawbones_reading::{Ident, UtcNanos};
use sawbones_serial_tap::modbus::{pair, ExchangeOutcome};
use sawbones_serial_tap::scan::FrameProtocol;
use sawbones_serial_tap::score::{pick, score, Pick, PickRule};
use sawbones_serial_tap::segment::{segment, SegmentConfig};
use sawbones_serial_tap::summary::summarise;
use sawbones_serial_tap::{
    synthetic, Capture, CaptureWriter, Limits, LineSettings, StopReason, Tap, TapConfig,
};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn fixtures() -> [(&'static str, Capture); 2] {
    [
        ("synthetic-eg4-rs485.jsonl", synthetic::fixture_eg4_rs485()),
        ("synthetic-jbd-rs485.jsonl", synthetic::fixture_jbd_rs485()),
    ]
}

fn encode(c: &Capture) -> Vec<u8> {
    c.write_jsonl(Vec::new(), Limits::DEFAULT).unwrap()
}

#[test]
fn committed_fixtures_match_their_generators() {
    let regenerate = std::env::var_os("SAWBONES_REGENERATE_FIXTURES").is_some();
    for (name, capture) in fixtures() {
        let path = fixtures_dir().join(name);
        let want = encode(&capture);
        if regenerate {
            fs::write(&path, &want).unwrap();
        }
        let have = fs::read(&path).unwrap_or_else(|_| panic!("{name} is missing"));
        assert!(have == want, "{name} differs from its generator");
        assert_eq!(
            Capture::read_jsonl(&have[..], Limits::DEFAULT).unwrap(),
            capture
        );
    }
}

#[test]
fn every_fixture_file_is_labelled_synthetic() {
    for entry in fs::read_dir(fixtures_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let bytes = fs::read(&path).unwrap();
        let c = Capture::read_jsonl(&bytes[..], Limits::DEFAULT).unwrap();
        assert!(
            c.header.label.as_str().contains("synthetic"),
            "{} is not labelled synthetic",
            path.display()
        );
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("synthetic-"), "{name}");
    }
}

#[test]
fn the_eg4_fixture_analyses_end_to_end() {
    let bytes = fs::read(fixtures_dir().join("synthetic-eg4-rs485.jsonl")).unwrap();
    let c = Capture::read_jsonl(&bytes[..], Limits::DEFAULT).unwrap();
    let seg = segment(&c, &SegmentConfig::default());
    assert!(seg
        .frames
        .iter()
        .all(|f| f.protocol == FrameProtocol::ModbusRtu));
    let ex = pair(&seg.frames);
    let missing = ex
        .iter()
        .filter(|e| e.outcome == ExchangeOutcome::NoResponse)
        .count();
    let exceptions = ex
        .iter()
        .filter(|e| matches!(e.outcome, ExchangeOutcome::Exception(2)))
        .count();
    assert_eq!((missing, exceptions), (2, 1));
    assert!(ex
        .iter()
        .filter(|e| e.outcome == ExchangeOutcome::Answered)
        .all(|e| e.size_consistent == Some(true)));
    let s = summarise(&c, &SegmentConfig::default());
    assert_eq!(s.exchanges.answered, 21);
    let json = serde_json::to_string(&s).unwrap();
    assert!(!json.contains('.'), "no floats in the summary: {json}");
}

#[test]
fn the_right_baud_is_found_from_captures_not_assumed() {
    // At the right baud the host hears the fixture; at the wrong ones it
    // hears what a mis-clocked UART makes of it: noise.
    let right = synthetic::fixture_eg4_rs485();
    let len = right.total_bytes() as usize;
    let mut candidates = vec![score(&right, &SegmentConfig::default())];
    for (line, seed) in [("19200-8N1", 1), ("4800-8N1", 2), ("2400-8N1", 3)] {
        let mut wrong = right.clone();
        wrong.header.line_settings = line.parse().unwrap();
        let noise = synthetic::noise(len, seed);
        let mut at = 0;
        for chunk in &mut wrong.chunks {
            let n = chunk.bytes.len();
            chunk.bytes = noise[at..at + n].to_vec();
            at += n;
        }
        candidates.push(score(&wrong, &SegmentConfig::default()));
    }
    assert_eq!(
        pick(&candidates, PickRule::default()),
        Pick::Found(LineSettings::common_9600_8n1())
    );
}

#[test]
fn a_tap_replaying_the_fixture_writes_the_same_bytes() {
    let source = synthetic::fixture_jbd_rs485();
    let steps: Vec<Step> = source
        .chunks
        .iter()
        .map(|c| Step::Reply(c.bytes.clone()))
        .collect();
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(synthetic::FIXTURE_START_NANOS));
    let writer = CaptureWriter::new(Vec::new(), source.header.clone(), Limits::DEFAULT).unwrap();
    let mut config = TapConfig::new();
    config.max_reads = source.chunks.len() as u64;
    config.read_timeout = Duration::from_millis(1);
    let mut tap = Tap::new(
        Ident::new("jbd_tap").unwrap(),
        "test@9600-8N1",
        ScriptedLink::new(steps),
        writer,
        std::sync::Arc::new(clock),
        config,
    )
    .unwrap();
    assert_eq!(tap.run().unwrap(), StopReason::ReadCap);
    let (out, counters) = tap.finish().unwrap();
    let back = Capture::read_jsonl(&out[..], Limits::DEFAULT).unwrap();
    assert_eq!(back.bytes(), source.bytes());
    assert_eq!(counters.frames, 15);
    assert_eq!(counters.bytes, source.total_bytes());
}
