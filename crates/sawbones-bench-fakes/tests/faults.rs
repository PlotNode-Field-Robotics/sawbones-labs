//! Fault injection against the real `saw-bench --config` binary.
//!
//! Every test starts the fake bench (real pseudo-terminals, fake trees),
//! the real host against it, and speaks MCP over stdio. Each test's comment
//! states what the host must do. Bounds are stated in `common`: a reply
//! later than `REPLY_BOUND` is a hang, a state not reached within
//! `STATE_BOUND` is a failure.
//!
//! The fakes come from the same unverified vendor documents as the readers:
//! these tests show how the host handles the documented faults, not how the
//! real devices fail.

#![cfg(target_os = "linux")]

mod common;

use std::os::unix::fs::FileTypeExt;
use std::time::{Duration, Instant};

use common::{Line, Rig};
use sawbones_xdm1241::sim::SIM_IDN;
use serde_json::json;

const IDS: [&str; 9] = [
    "meter", "usbpower", "climate", "probe", "dht", "accel", "lan", "radar", "brain",
];

const VBUS: &str = "usbpower/vbus";
const IBUS: &str = "usbpower/ibus";
const HWMON: &str = "sys/class/hwmon/hwmon3";

fn all_serving(r: &mut Rig) {
    for id in IDS {
        r.wait_serving(id);
    }
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// A reading that arrived at or before `fault_at` cannot be younger than
/// the time since then: a value the instrument no longer delivers must show
/// its true age, never a fresh one. `slack_ms` covers the device thread and
/// the host poll that was already under way when the fault landed.
fn assert_not_refreshed(line: &Line, fault_at: Instant, before_call: Duration, slack_ms: u64) {
    let _ = fault_at;
    assert!(
        line.age_ms + slack_ms >= u64::try_from(before_call.as_millis()).unwrap(),
        "a reading the device no longer delivers looks fresh: {line:?}, {before_call:?} since the fault"
    );
}

/// Reads `instrument` and returns the line for `source`, with how long ago
/// the fault was when the call began.
fn probe(r: &mut Rig, instrument: &str, source: &str, fault_at: Instant) -> (Line, Duration) {
    let before = fault_at.elapsed();
    let reads = r.read(instrument);
    let line = reads
        .line(source)
        .unwrap_or_else(|| panic!("no {source} line in\n{}", reads.text));
    (line, before)
}

fn is_char_device(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.file_type().is_char_device())
}

// ---------------------------------------------------------------------
// The real path, no fault.
// ---------------------------------------------------------------------

/// The host must open the meter and the radar through the real serial path
/// (link resolved to a character device, exclusive open, raw mode), serve
/// every instrument, send the meter only its fixed queries and the radar
/// nothing at all.
#[test]
fn baseline_the_real_path_serves_every_instrument() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    for port in ["dev/meter", "dev/radar"] {
        let path = r.dir().join(port);
        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{port} is a stable symbolic link"
        );
        assert!(
            is_char_device(&path),
            "{port} resolves to a character device"
        );
    }
    sleep(1000);
    let meter = r.read("meter");
    let l = meter.line("meter/primary").expect("a meter reading");
    assert_eq!(
        (l.quantity.as_str(), l.value.as_str()),
        ("volt_dc", "5.0123")
    );
    assert!(!l.stale && l.age_ms < 2000, "{l:?}");
    let radar = r.read("radar");
    assert_eq!(radar.line("radar/presence").unwrap().value, "1");
    assert_eq!(radar.line("radar/moving_distance").unwrap().value, "0.81");
    let power = r.read("usbpower");
    assert_eq!(power.line(VBUS).unwrap().value, "5.012");
    let inv = r.inventory();
    for id in IDS {
        assert_eq!(inv.state(id), "serving", "{id}");
        assert_eq!(inv.opened(id), 1, "{id} was opened once");
        // `lan` also runs the real `ethtool -S eth0` (its path is fixed in
        // shipping code, so the fake cannot stand in for it): where ethtool
        // is installed the call fails on the fake interface, which is a
        // partial poll. Its state is asserted, its counters are not.
        if id != "lan" {
            assert_eq!(inv.counter(id, "failures in a row"), 0, "{id}");
        }
    }
    assert!(r
        .status()
        .contains("9 instrument(s), 9 serving, 0 starting, 0 withheld"));
    assert!(
        r.bench.meter_received_only_fixed_queries(),
        "the meter received only the fixed read queries: {:?}",
        r.bench.meter_control().received()
    );
    assert!(r.bench.meter_control().received_count() > 0);
    // The radar is listen-only at the operating-system level: the host
    // holds its port open read-only, so the kernel refuses any write. (The
    // fake cannot count bytes the host wrote: a pseudo-terminal echoes our
    // own frames back before the host sets raw mode, which is
    // indistinguishable from input.)
    assert_eq!(
        r.host_access_mode("dev/radar"),
        Some(0),
        "radar port is read-only"
    );
    assert_eq!(
        r.host_access_mode("dev/meter"),
        Some(2),
        "meter port is read-write"
    );
    r.assert_alive();
}

// ---------------------------------------------------------------------
// The meter.
// ---------------------------------------------------------------------

/// Unplug: the host must withhold the meter (its link went away, or its
/// port cannot be opened), never serve its last value as current (`read`
/// says STALE, is an error, and the age keeps growing), keep serving every
/// other instrument, not crash or hang, and after the replug re-open the
/// port, re-identify the meter as the pinned instrument and serve fresh
/// values again (host docs: "a fresh reader must identify as the identity
/// the host pinned").
#[test]
fn meter_unplug_withholds_honestly_and_replug_recovers() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    let fault_at = Instant::now();
    r.inject("meter unplug");
    let deadline = Instant::now() + Duration::from_secs(2);
    while r.bench.plugged(sawbones_bench_fakes::Device::Meter) {
        assert!(Instant::now() < deadline, "the fake did not unplug");
        sleep(10);
    }
    let inv = r.wait_withheld("meter");
    let state = inv.state("meter");
    assert!(
        state.contains("its link went away")
            || state.contains("could not be opened")
            || state.contains("faulted"),
        "{state}"
    );
    sleep(1500);
    let before = fault_at.elapsed();
    let reads = r.read("meter");
    assert!(
        reads.text.contains("STALE: instrument meter is withheld"),
        "{}",
        reads.text
    );
    let line = reads
        .line("meter/primary")
        .expect("the last value is still shown");
    assert!(line.stale, "{line:?}");
    assert_not_refreshed(&line, fault_at, before, 500);
    for id in ["usbpower", "radar", "brain"] {
        assert_eq!(r.inventory().state(id), "serving", "{id} is unaffected");
    }
    assert!(r.status().contains("1 withheld"));
    r.assert_alive();

    r.inject("meter replug");
    let inv = r.wait_serving("meter");
    assert!(inv.opened("meter") >= 2, "{}", inv.0);
    assert!(inv.reidentified("meter") >= 1, "{}", inv.0);
    sleep(600);
    let reads = r.read("meter");
    let line = reads.line("meter/primary").unwrap();
    assert!(!line.stale && line.age_ms < 2000, "{line:?}");
    assert_eq!(line.value, "5.0123");
    assert!(r.bench.meter_received_only_fixed_queries());
}

/// Silence (the device stops answering): the host must serve no value
/// newer than the last one the meter gave (the age keeps growing), count
/// timeouts, withhold the meter after the documented three failures in a
/// row, answer every MCP call within the bound meanwhile, and recover when
/// the meter speaks again.
#[test]
fn meter_silence_is_a_timeout_then_a_withhold_and_recovers() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    let fault_at = Instant::now();
    r.inject("meter silence");
    let inv = r.wait_inventory("meter timing out", |i| i.counter("meter", "timeouts") >= 1);
    assert!(inv.counter("meter", "timeouts") >= 1);
    let (line, before) = probe(&mut r, "meter", "meter/primary", fault_at);
    assert_not_refreshed(&line, fault_at, before, 500);
    let inv = r.wait_withheld("meter");
    let state = inv.state("meter");
    assert!(
        state.contains("faulted") || state.contains("did not identify"),
        "{state}"
    );
    // Not asserted: a cumulative count. Counters belong to a reader, and
    // the host replaces a reader that fails, so the one shown may have seen
    // fewer than three timeouts (the earlier check saw at least one).
    let (line, before) = probe(&mut r, "meter", "meter/primary", fault_at);
    assert!(line.stale);
    assert_not_refreshed(&line, fault_at, before, 500);
    assert!(
        r.slowest_reply < common::REPLY_BOUND,
        "slowest reply {:?}",
        r.slowest_reply
    );
    r.assert_alive();

    r.inject("meter resume");
    r.wait_serving("meter");
    sleep(800);
    let line = r.read("meter").line("meter/primary").unwrap();
    assert!(
        !line.stale && line.age_ms < 2500 && line.value == "5.0123",
        "{line:?}"
    );
}

/// A reply cut in half with no terminator, then silence: the host must
/// never serve the half reply as a value (`5.01` for `5.0123`), must count
/// the failure honestly, and must recover with correct values after the
/// meter speaks again.
#[test]
fn meter_reply_cut_in_half_is_never_a_value() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    r.inject("meter stall-mid-reply");
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut saw_failure = false;
    while Instant::now() < deadline {
        let reads = r.read("meter");
        for l in reads.lines() {
            if l.source == "meter/primary" {
                assert_eq!(
                    (l.quantity.as_str(), l.value.as_str()),
                    ("volt_dc", "5.0123"),
                    "{l:?}"
                );
            }
        }
        let inv = r.inventory();
        if inv.counter("meter", "timeouts") + inv.counter("meter", "malformed") >= 1 {
            saw_failure = true;
            break;
        }
        sleep(150);
    }
    assert!(
        saw_failure,
        "the cut reply was counted as a timeout or a malformed reply"
    );
    r.inject("meter resume");
    let inv = r.wait_serving("meter");
    assert_eq!(inv.state("meter"), "serving");
    sleep(800);
    let l = r.read("meter").line("meter/primary").unwrap();
    assert!(!l.stale && l.value == "5.0123" && l.age_ms < 2500, "{l:?}");
    r.assert_alive();
}

/// Junk in front of a reply, in the same write (the reader sees one line:
/// junk plus the reply): the host must count a malformed reply, never turn
/// the line into a value, and keep serving correct values afterwards.
/// Deterministic: the junk always prefixes a reply line.
#[test]
fn meter_garbage_in_front_of_a_reply_is_counted_and_never_a_value() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    r.inject("meter garbage-in-reply");
    let inv = r.wait_inventory("a malformed reply counted", |i| {
        i.counter("meter", "malformed") >= 1
    });
    assert!(inv.counter("meter", "malformed") >= 1);
    only_good_values_then_recovers(&mut r);
}

/// Junk in the same read as a reply, after the reply's line: the reader's
/// `prepare` "drops everything stale before a new command", so the junk is
/// dropped. The host must never serve it as a value, must keep serving
/// without a failure, and must count the dropped bytes (#358: it used to be
/// invisible to health). Deterministic: the junk always shares a read with
/// the reply.
#[test]
fn meter_noise_after_a_reply_is_dropped_not_served() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    assert_eq!(r.inventory().counter("meter", "discarded"), 0);
    r.inject("meter garbage-after-reply");
    sleep(1500);
    let inv = r.inventory();
    assert_eq!(inv.state("meter"), "serving", "{}", inv.0);
    assert_eq!(inv.counter("meter", "failures in a row"), 0, "{}", inv.0);
    only_good_values_then_recovers(&mut r);
}

/// #358: junk that arrived in the same read as the end of a reply is
/// discarded by the next send; the host must count those bytes, show the
/// count in `inventory` (a number only, host-written), and serve nothing
/// from them. Without the fix health said nothing and a noisy link looked
/// healthy.
#[test]
fn regression_358_noise_after_a_reply_is_counted_and_shown() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    let before = r.inventory().counter("meter", "discarded");
    r.inject("meter garbage-after-reply");
    let inv = r.wait_inventory("the discarded noise counted", |i| {
        i.counter("meter", "discarded") > before
    });
    assert_eq!(inv.state("meter"), "serving", "{}", inv.0);
    assert_eq!(inv.counter("meter", "malformed"), 0, "{}", inv.0);
    // A number, in the host's own words: no device text on that line.
    let line = inv
        .0
        .lines()
        .find(|l| l.trim_start().starts_with("health") && l.contains("discarded"))
        .unwrap();
    assert!(line.contains("stale byte(s)"), "{line}");
    only_good_values_then_recovers(&mut r);
    // A clean link adds nothing: the count stops rising once the junk is gone.
    let after = r.inventory().counter("meter", "discarded");
    sleep(1500);
    assert_eq!(r.inventory().counter("meter", "discarded"), after);
}

/// Junk that arrives unasked at an arbitrary moment: where it lands decides
/// what the reader does (in front of a reply: a malformed reply is counted;
/// in the same read as the previous reply: silently dropped; both seen on
/// real runs, see the report), so this test asserts only what holds either
/// way: no value but 5.0123, no crash, still serving with a fresh reading.
/// The outcome is printed so a run shows which path it took.
#[test]
fn meter_unasked_garbage_is_never_a_value() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    for _ in 0..5 {
        r.inject("meter garbage");
        sleep(700);
    }
    let inv = r.inventory();
    eprintln!(
        "unasked garbage: written/lost {:?}, malformed counted {}, state {}",
        r.bench.meter_garbage_counts(),
        inv.counter("meter", "malformed"),
        inv.state("meter")
    );
    only_good_values_then_recovers(&mut r);
}

/// The reads that follow junk: only `volt_dc = 5.0123`, serving, fresh.
fn only_good_values_then_recovers(r: &mut Rig) {
    for _ in 0..10 {
        let reads = r.read("meter");
        for l in reads.lines() {
            assert_eq!(l.value, "5.0123", "{l:?}");
            assert_eq!(l.quantity, "volt_dc");
        }
        sleep(100);
    }
    let inv = r.wait_serving("meter");
    assert_eq!(inv.state("meter"), "serving");
    sleep(800);
    let l = r.read("meter").line("meter/primary").unwrap();
    assert!(!l.stale && l.age_ms < 2500, "{l:?}");
    r.assert_alive();
}

/// A slow meter inside the reader's bound (each reply 300 ms, the reader
/// waits 4 x 500 ms): the host must keep serving, count no timeout, and
/// show true ages (the value is never older than its reply, never fresher).
#[test]
fn meter_slow_within_the_bound_is_served() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    r.inject("meter slow 300");
    sleep(5000);
    let inv = r.inventory();
    assert_eq!(inv.state("meter"), "serving", "{}", inv.0);
    assert_eq!(inv.counter("meter", "timeouts"), 0, "{}", inv.0);
    let l = r.read("meter").line("meter/primary").unwrap();
    assert_eq!(l.value, "5.0123");
    assert!(l.age_ms < 4000, "{l:?}");
    assert!(r.slowest_reply < common::REPLY_BOUND);
    r.assert_alive();
}

/// A meter slower than the reader's bound (each reply 2.6 s): the host must
/// count a failure (a timeout, or a late reply caught as malformed), never serve a late reply as the answer to a different
/// question (only `volt_dc = 5.0123` may ever appear), answer MCP within
/// the bound, and recover once the meter is quick again.
#[test]
fn meter_too_slow_is_a_timeout_and_recovers() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    r.inject("meter slow 2600");
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let reads = r.read("meter");
        for l in reads.lines() {
            assert_eq!(
                (l.quantity.as_str(), l.value.as_str()),
                ("volt_dc", "5.0123"),
                "{l:?}"
            );
        }
        // Health counters belong to a reader and the host replaces a reader
        // that fails, so look for any sign: a timeout, a reply that could
        // not be parsed (a late answer to an earlier question), or a re-open.
        let inv = r.inventory();
        if inv.counter("meter", "timeouts") + inv.counter("meter", "malformed") >= 1
            || inv.opened("meter") >= 2
        {
            break;
        }
        assert!(Instant::now() < deadline, "no failure counted\n{}", inv.0);
        sleep(200);
    }
    assert!(
        r.slowest_reply < common::REPLY_BOUND,
        "{:?}",
        r.slowest_reply
    );
    r.inject("meter resume");
    // Late replies are still in flight for a few seconds; the host
    // resynchronises on its own.
    let inv = r.wait_serving("meter");
    assert_eq!(inv.state("meter"), "serving");
    sleep(3000);
    let l = r.read("meter").line("meter/primary").unwrap();
    assert!(!l.stale && l.value == "5.0123" && l.age_ms < 3000, "{l:?}");
    r.assert_alive();
}

/// The meter is swapped for another unit on the same port (`*IDN?`
/// changes): the host must withhold it as a different instrument (a
/// latched refusal: it stays withheld, for many polls, while the impostor
/// answers), show the identity it gave fenced as untrusted data and marked
/// as not matching, never serve a fresh reading from it, and serve again
/// only once the pinned identity answers (host docs).
#[test]
fn meter_identity_change_latches_and_recovers_only_for_the_pinned_identity() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    let fault_at = Instant::now();
    r.inject("meter identity OWON,XDM1241,00000002,V4.3.0,3");
    let inv = r.wait_withheld("meter");
    assert!(
        inv.state("meter").contains("a different instrument"),
        "{}",
        inv.state("meter")
    );
    // `inventory` carries none of the device's words; `describe` does.
    assert!(!inv.0.contains("00000002"), "{}", inv.0);
    let words = r.describe("meter");
    assert!(
        words.contains("instrument meter gave (does not match the pinned identity) serial:"),
        "{words}"
    );
    // Latched: still withheld a few seconds later although the impostor
    // keeps answering correctly.
    sleep(3000);
    let inv = r.inventory();
    assert!(
        inv.state("meter").contains("a different instrument"),
        "{}",
        inv.0
    );
    let before = fault_at.elapsed();
    let reads = r.read("meter");
    assert!(
        reads.text.contains("STALE: instrument meter"),
        "{}",
        reads.text
    );
    let line = reads.line("meter/primary").unwrap();
    assert!(line.stale);
    assert_not_refreshed(&line, fault_at, before, 6000);
    r.assert_alive();

    r.inject(&format!("meter identity {SIM_IDN}"));
    let inv = r.wait_serving("meter");
    assert!(inv.reidentified("meter") >= 1, "{}", inv.0);
    sleep(600);
    let l = r.read("meter").line("meter/primary").unwrap();
    assert!(!l.stale && l.age_ms < 2000, "{l:?}");
}

/// #347: at the first moment the host shows the meter withheld as a
/// different instrument, the lines labelled as what the device gave must show
/// what it gave (the new serial), fenced as outside text, and not the pinned
/// serial. Before the fix the first inventories showed the pinned serial
/// under the label "gave (does not match the pinned identity)".
#[test]
fn regression_347_an_identity_change_shows_the_identity_the_device_gave() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    r.inject("meter identity OWON,XDM1241,00000002,V4.3.0,3");
    let inv = r.wait_withheld("meter");
    assert!(
        inv.state("meter").contains("a different instrument"),
        "{}",
        inv.0
    );
    // The fenced block that follows the label, up to its end marker.
    let words = r.describe("meter");
    let label = "instrument meter gave (does not match the pinned identity) serial:";
    let at = words
        .find(label)
        .unwrap_or_else(|| panic!("no label in\n{words}"));
    let block: String = words[at..]
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with("<<<END_UNTRUSTED_DATA"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        block.contains("00000002"),
        "shows the serial it gave: {block}\n{words}"
    );
    assert!(
        !block.contains("00000001"),
        "shows the pinned serial: {block}\n{words}"
    );
    // Host-written lines never carry the device's text: only the fenced block
    // of `describe` does, and `inventory` carries none.
    assert!(!inv.0.contains("00000002"), "{}", inv.0);
    for l in words.lines() {
        if l.contains("00000002") {
            assert!(
                !l.starts_with("instrument meter ("),
                "device text in a host line: {l}"
            );
            assert!(!l.contains("health"), "device text in a host line: {l}");
        }
    }
    r.assert_alive();
}

/// The dial is turned in the middle of a poll: the host must keep the meter
/// serving (a turned dial is not a fault), never label a value with a
/// function it was not read under (the quantity is `volt_dc` until the new
/// function is read, then `res`, never back), send only the fixed queries
/// (the host does not switch the meter's function; the person did).
#[test]
fn meter_dial_turned_mid_poll_never_mislabels() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(400);
    // Before the dial is turned the meter serves `volt_dc` (#385: on a slow
    // runner the polls after the turn can all pass before the loop's first
    // read, so the loop alone may never see it).
    let before = r.read("meter").line("meter/primary").expect("a meter line");
    assert_eq!(
        before.quantity, "volt_dc",
        "regression_385: the meter serves volt_dc before the turn: {before:?}"
    );
    r.inject("meter dial-after 3 res");
    let mut quantities: Vec<String> = vec![before.quantity.clone()];
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(l) = r.read("meter").line("meter/primary") {
            if quantities.last() != Some(&l.quantity) {
                quantities.push(l.quantity.clone());
            }
            assert_eq!(l.value, "5.0123", "{l:?}");
            if l.quantity == "res" {
                break;
            }
        }
        sleep(100);
    }
    assert_eq!(
        quantities,
        ["volt_dc", "res"],
        "volt_dc, then res, never back"
    );
    sleep(1200);
    let l = r.read("meter").line("meter/primary").unwrap();
    assert_eq!(l.quantity, "res", "{l:?}");
    assert_eq!(r.inventory().state("meter"), "serving");
    assert!(r.bench.meter_received_only_fixed_queries());
    r.assert_alive();
}

// ---------------------------------------------------------------------
// The radar.
// ---------------------------------------------------------------------

/// Unplug and replug of the radar (listen-only): the host must withhold it
/// honestly with its last values stale, and serve fresh frames again after
/// the replug; the radar port never receives a byte.
#[test]
fn radar_unplug_withholds_honestly_and_replug_recovers() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    let fault_at = Instant::now();
    r.inject("radar unplug");
    r.wait_withheld("radar");
    sleep(1200);
    let (line, before) = probe(&mut r, "radar", "radar/presence", fault_at);
    assert!(line.stale);
    assert_not_refreshed(&line, fault_at, before, 500);
    assert_eq!(r.inventory().state("usbpower"), "serving");
    r.inject("radar replug");
    let inv = r.wait_serving("radar");
    assert!(inv.opened("radar") >= 2, "{}", inv.0);
    sleep(600);
    let l = r.read("radar").line("radar/presence").unwrap();
    assert!(!l.stale && l.age_ms < 1500 && l.value == "1", "{l:?}");
    r.assert_alive();
}

/// The radar goes silent after sending frames: per the radar reader's docs
/// silence is quiet for three polls and then a timeout. The host must serve
/// no reading newer than the last frame, withhold it as faulted because it
/// went silent (not as a lost link: the port is present and open), keep its
/// timeout count and never reset it, keep the one reader it has open (no
/// reopen while the port is present and merely silent: opening a serial port
/// can toggle control lines), and serve again when frames resume.
#[test]
fn radar_silence_is_quiet_then_a_timeout_then_a_withhold() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    let fault_at = Instant::now();
    r.inject("radar silence");
    sleep(300);
    let (line, before) = probe(&mut r, "radar", "radar/presence", fault_at);
    assert_not_refreshed(&line, fault_at, before, 500);
    let inv = r.wait_withheld("radar");
    assert!(
        inv.state("radar").contains("it is silent"),
        "silence must not be reported as a lost link: {}",
        inv.0
    );
    assert!(!inv.state("radar").contains("link went away"), "{}", inv.0);
    assert!(inv.counter("radar", "timeouts") >= 3, "{}", inv.0);
    // Still withheld as silent, never flapping to a lost link, never
    // reopened, and the timeout count only grows, for as long as it is
    // silent. (36 opens in 8 s was the fault, #363.)
    let mut last_timeouts = inv.counter("radar", "timeouts");
    for _ in 0..30 {
        let inv = r.inventory();
        assert!(inv.state("radar").contains("it is silent"), "{}", inv.0);
        assert_eq!(inv.opened("radar"), 1, "the port was reopened: {}", inv.0);
        let t = inv.counter("radar", "timeouts");
        assert!(t >= last_timeouts, "timeouts went back: {}", inv.0);
        last_timeouts = t;
        sleep(150);
    }
    let (line, before) = probe(&mut r, "radar", "radar/presence", fault_at);
    assert!(line.stale);
    assert_not_refreshed(&line, fault_at, before, 500);
    r.inject("radar resume");
    let inv = r.wait_serving("radar");
    assert_eq!(inv.opened("radar"), 1, "{}", inv.0);
    sleep(600);
    let l = r.read("radar").line("radar/presence").unwrap();
    assert!(!l.stale && l.age_ms < 1500, "{l:?}");
}

/// #363: the same fault under its own name, for the regression guard. A radar
/// that only went quiet is "faulted, silent" with its timeout count, its
/// port is opened once, and it is never called a lost link.
#[test]
fn regression_363_silent_radar_is_not_a_lost_link_and_is_not_reopened() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    r.inject("radar silence");
    let inv = r.wait_withheld("radar");
    assert!(inv.state("radar").contains("it is silent"), "{}", inv.0);
    sleep(4000);
    let inv = r.inventory();
    assert!(inv.state("radar").contains("it is silent"), "{}", inv.0);
    assert!(inv.counter("radar", "timeouts") >= 3, "{}", inv.0);
    assert_eq!(inv.opened("radar"), 1, "{}", inv.0);
    assert_eq!(inv.reidentified("radar"), 0, "{}", inv.0);
    r.assert_alive();
}

/// Half a frame, then silence, then the stream resumes: the host must never
/// serve a value from the half frame, and every radar reading it ever
/// serves must be one of the real frame's values (the decoder resynchronises
/// on the next header).
#[test]
fn radar_partial_frame_then_silence_never_yields_a_value() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    r.inject("radar partial");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        for l in r.read("radar").lines() {
            let ok = match l.source.as_str() {
                "radar/presence" | "radar/stationary" => l.value == "1",
                "radar/moving" => l.value == "0",
                "radar/moving_distance" => l.value == "0.81",
                "radar/stationary_energy" => l.value == "59",
                _ => true,
            };
            assert!(ok, "a value that is not in the frame: {l:?}");
        }
        if r.inventory().state("radar").starts_with("withheld") {
            break;
        }
        assert!(Instant::now() < deadline, "never withheld");
        sleep(200);
    }
    r.inject("radar resume");
    r.wait_serving("radar");
    sleep(800);
    let reads = r.read("radar");
    assert_eq!(reads.line("radar/moving_distance").unwrap().value, "0.81");
    assert!(!reads.line("radar/presence").unwrap().stale);
    r.assert_alive();
}

/// Junk between frames (a header with an impossible length, stray footers):
/// the host must stay up and serving with correct values, and the radar
/// must show no failure in a row.
#[test]
fn radar_garbage_between_frames_is_skipped() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    for _ in 0..5 {
        r.inject("radar garbage");
        sleep(500);
        for l in r.read("radar").lines() {
            if l.source == "radar/moving_distance" {
                assert_eq!(l.value, "0.81", "{l:?}");
            }
        }
    }
    let inv = r.inventory();
    assert_eq!(inv.state("radar"), "serving", "{}", inv.0);
    assert_eq!(inv.counter("radar", "failures in a row"), 0, "{}", inv.0);
    let l = r.read("radar").line("radar/presence").unwrap();
    assert!(!l.stale && l.age_ms < 1500, "{l:?}");
    r.assert_alive();
}

/// A radar slower than the reader expects (one frame every 1.5 s against a
/// 200 ms poll): the radar reader's docs say silence is a timeout after
/// three quiet polls, so the host must mark the radar honestly (timeouts
/// counted, then withheld) and never serve a wrong value; at the normal
/// rate it serves again.
#[test]
fn radar_slow_frames_are_marked_honestly() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    r.inject("radar slow 1500");
    let inv = r.wait_inventory("radar timing out", |i| i.counter("radar", "timeouts") >= 1);
    assert!(inv.counter("radar", "timeouts") >= 1);
    for l in r.read("radar").lines() {
        if l.source == "radar/moving_distance" {
            assert_eq!(l.value, "0.81");
        }
    }
    r.inject("radar resume");
    sleep(4000);
    let inv = r.wait_serving("radar");
    assert_eq!(inv.state("radar"), "serving");
    r.assert_alive();
}

// ---------------------------------------------------------------------
// The sysfs sensors.
// ---------------------------------------------------------------------

/// One attribute of the power meter vanishes (VBUS). The host must keep
/// serving the channels that read, show VBUS with its true and growing age
/// (never re-stamped), mark VBUS stale in the `read` reply after the stated
/// bound while the others stay fresh, say in the instrument's health that a
/// channel is missing (#348: it used to say nothing), and show a fresh VBUS
/// again, unmarked, when the file is back.
#[test]
fn sysfs_attribute_vanishes_partial_poll_is_honest() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    let fault_at = Instant::now();
    r.inject(&format!("sysfs vanish {HWMON}/in0_input"));
    sleep(2000);
    let before = fault_at.elapsed();
    let reads = r.read("usbpower");
    let vbus = reads.line(VBUS).expect("VBUS is still shown");
    assert_not_refreshed(&vbus, fault_at, before, 500);
    let ibus = reads.line(IBUS).unwrap();
    assert!(
        ibus.age_ms < 1500,
        "the other channels stay fresh: {ibus:?}"
    );
    assert_eq!(r.inventory().state("usbpower"), "serving");
    r.inject(&format!("sysfs restore {HWMON}/in0_input"));
    sleep(800);
    let reads = r.read("usbpower");
    let vbus = reads.line(VBUS).unwrap();
    assert!(vbus.age_ms < 1500 && vbus.value == "5.012", "{vbus:?}");
    assert!(!vbus.stale, "{vbus:?}");
    assert!(!reads.text.contains("STALE CHANNEL"), "{}", reads.text);
    r.assert_alive();
}

/// #348: a channel file that vanishes while the instrument keeps serving.
/// After the stated bound (the larger of 5 poll periods and 3 s) the `read`
/// reply must mark that channel stale, name it in a host-written line, and
/// leave the others unmarked; the instrument's health must say a channel is
/// missing (Degraded, with a link error counted and the channel named in
/// `inventory`); and both must clear when the file is back. Each state is
/// waited for with a bounded deadline, not a fixed sleep; the bound itself is
/// tested exactly in the host's unit tests, where the clock is manual.
#[test]
fn regression_348_a_vanished_channel_file_is_marked_stale_and_health_says_so() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    r.inject(&format!("sysfs vanish {HWMON}/in0_input"));
    let reads = wait_read(&mut r, "usbpower", "VBUS marked stale", |t| {
        t.text.contains("STALE CHANNEL") && t.line(VBUS).is_some_and(|l| l.stale)
    });
    assert!(
        reads.text.contains("usbpower/vbus") && reads.text.contains("no new reading"),
        "{}",
        reads.text
    );
    let ibus = reads.line(IBUS).unwrap();
    assert!(!ibus.stale, "{ibus:?}");
    // Health says a channel is missing; the instrument is still serving.
    let inv = r.inventory();
    assert_eq!(inv.state("usbpower"), "serving", "{}", inv.0);
    assert!(inv.counter("usbpower", "link errors") >= 1, "{}", inv.0);
    let section = usbpower_section(&inv);
    assert!(section.contains("health Degraded"), "{section}");
    assert!(
        section.contains("not updating") && section.contains("usbpower/vbus"),
        "{section}"
    );
    // The file comes back: the marks go away.
    r.inject(&format!("sysfs restore {HWMON}/in0_input"));
    wait_read(&mut r, "usbpower", "VBUS fresh again", |t| {
        !t.text.contains("STALE CHANNEL") && t.line(VBUS).is_some_and(|l| !l.stale)
    });
    let inv = r.wait_inventory("not updating cleared", |i| {
        !usbpower_section(i).contains("not updating")
    });
    assert!(!usbpower_section(&inv).contains("not updating"));
}

fn usbpower_section(inv: &common::Inventory) -> String {
    let at = inv.0.find("instrument usbpower (").unwrap();
    inv.0[at..].lines().take(5).collect::<Vec<_>>().join("\n")
}

/// Reads `instrument` until `done` holds, or panics after the state bound.
fn wait_read(
    r: &mut Rig,
    instrument: &str,
    what: &str,
    done: impl Fn(&common::Reads) -> bool,
) -> common::Reads {
    let deadline = Instant::now() + common::STATE_BOUND;
    loop {
        let reads = r.read(instrument);
        if done(&reads) {
            return reads;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {what}\n{}",
            reads.text
        );
        sleep(100);
    }
}

/// An attribute whose read fails with an I/O error (the nearest to a
/// device that stopped answering: a socket file, which every open fails
/// with `ENXIO` for any user, with no symlink involved): the host must count a link error,
/// never serve a fresh VBUS, stay up, and recover when the attribute is
/// healthy.
#[test]
fn sysfs_attribute_io_error_is_counted_and_never_fresh() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    let fault_at = Instant::now();
    r.inject(&format!("sysfs eio {HWMON}/in0_input"));
    let inv = r.wait_inventory("a link error counted", |i| {
        i.counter("usbpower", "link errors") >= 1
    });
    assert!(inv.counter("usbpower", "link errors") >= 1);
    sleep(1500);
    let before = fault_at.elapsed();
    let vbus = r.read("usbpower").line(VBUS).unwrap();
    assert_not_refreshed(&vbus, fault_at, before, 500);
    r.inject(&format!("sysfs restore {HWMON}/in0_input"));
    r.wait_inventory("usbpower healthy again", |i| {
        i.counter("usbpower", "failures in a row") == 0
    });
    sleep(800);
    let vbus = r.read("usbpower").line(VBUS).unwrap();
    assert!(vbus.age_ms < 1500, "{vbus:?}");
    r.assert_alive();
}

/// Out-of-range and unparsable values: the host must never serve a value
/// outside the sensor's documented bounds (the DHT22 temperature is bounded
/// to -40..125 C) nor text that is not a number, must count a malformed
/// reading, keep serving the sensor's other channel, and serve the real
/// temperature again when the file is right.
#[test]
fn sysfs_out_of_range_and_garbage_values_are_never_served() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    let attr = "sys/bus/iio/devices/iio:device0/in_temp_input";
    for bad in ["999000", "-273000", "not-a-number"] {
        r.inject(&format!("sysfs value {attr} {bad}"));
        let want = r.inventory().counter("dht", "malformed") + 1;
        r.wait_inventory("a malformed reading counted", |i| {
            i.counter("dht", "malformed") >= want
        });
        for _ in 0..5 {
            let reads = r.read("dht");
            if let Some(t) = reads.line("dht/temp") {
                assert_eq!(t.value, "31.000", "{bad}: {t:?}");
            }
            let h = reads
                .line("dht/humidity_relative")
                .expect("the other channel is served");
            assert!(h.age_ms < 2000, "{h:?}");
            sleep(100);
        }
        r.inject(&format!("sysfs restore {attr}"));
        sleep(700);
    }
    let t = r.read("dht").line("dht/temp").unwrap();
    assert!(t.age_ms < 1500 && t.value == "31.000", "{t:?}");
    r.assert_alive();
}

/// The whole power meter directory vanishes: the host must withhold the
/// instrument (its reader cannot be rebuilt: discovery finds nothing), show
/// the last values as STALE with true ages, and find the directory again
/// when it returns.
#[test]
fn sysfs_directory_vanishes_withholds_and_recovers() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    sleep(600);
    let fault_at = Instant::now();
    r.inject(&format!("sysfs vanish {HWMON}"));
    r.wait_withheld("usbpower");
    sleep(1200);
    let before = fault_at.elapsed();
    let reads = r.read("usbpower");
    assert!(
        reads
            .text
            .contains("STALE: instrument usbpower is withheld"),
        "{}",
        reads.text
    );
    let vbus = reads.line(VBUS).unwrap();
    assert!(vbus.stale);
    assert_not_refreshed(&vbus, fault_at, before, 500);
    assert_eq!(
        r.inventory().state("climate"),
        "serving",
        "a sibling hwmon device is unaffected"
    );
    r.inject(&format!("sysfs restore {HWMON}"));
    let inv = r.wait_serving("usbpower");
    assert!(inv.opened("usbpower") >= 2, "{}", inv.0);
    sleep(600);
    let vbus = r.read("usbpower").line(VBUS).unwrap();
    assert!(!vbus.stale && vbus.age_ms < 1500, "{vbus:?}");
}

/// A sysfs device's identity changes (its driver `name` is another driver's):
/// the host must withhold it as a different instrument and keep it withheld
/// while the name is wrong (a latch), and serve it again only when the
/// pinned identity is back.
#[test]
fn sysfs_identity_change_latches_and_recovers_for_the_pinned_identity() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    let name = format!("{HWMON}/name");
    r.inject(&format!("sysfs value {name} cpu_thermal"));
    let inv = r.wait_withheld("usbpower");
    assert!(
        inv.state("usbpower").contains("a different instrument"),
        "{}",
        inv.state("usbpower")
    );
    sleep(2500);
    let inv = r.inventory();
    assert!(inv.state("usbpower").starts_with("withheld"), "{}", inv.0);
    assert!(
        inv.state("usbpower").contains("a different instrument"),
        "{}",
        inv.0
    );
    let reads = r.read("usbpower");
    assert!(
        reads.text.contains("STALE: instrument usbpower"),
        "{}",
        reads.text
    );
    assert!(reads.line(VBUS).unwrap().stale);
    r.inject(&format!("sysfs restore {name}"));
    r.wait_serving("usbpower");
    r.assert_alive();
}

// ---------------------------------------------------------------------
// Everything at once, and the control file.
// ---------------------------------------------------------------------

/// Everything breaks at once: the host must answer every tool within the
/// bound, not crash, and report every broken instrument as not serving.
#[test]
fn every_tool_answers_while_everything_is_broken() {
    let mut r = Rig::start(200);
    all_serving(&mut r);
    for line in [
        "meter unplug",
        "radar unplug",
        "sysfs vanish sys/class/hwmon/hwmon3",
        "sysfs eio sys/class/hwmon/hwmon4/temp1_input",
        "sysfs value sys/bus/iio/devices/iio:device0/in_temp_input 999000",
        "sysfs vanish sys/bus/w1/devices/28-00000000abcd/temperature",
    ] {
        r.inject(line);
    }
    r.wait_withheld("meter");
    r.wait_withheld("radar");
    r.wait_withheld("usbpower");
    for (tool, args) in [
        ("bench_status", json!({})),
        ("inventory", json!({})),
        ("inventory", json!({ "kind": "usb" })),
        ("describe", json!({ "item_id": "usb/1-1.3" })),
        ("describe", json!({ "item_id": "instrument/meter" })),
        ("read", json!({ "instrument": "meter" })),
        ("read", json!({ "instrument": "climate" })),
        ("read", json!({ "instrument": "probe" })),
        ("crosscheck", json!({})),
        ("energy", json!({})),
        ("joints", json!({})),
        ("session_query", json!({})),
    ] {
        let started = Instant::now();
        let (text, _) = r.call(tool, args);
        assert!(!text.is_empty(), "{tool}");
        assert!(
            started.elapsed() < common::REPLY_BOUND,
            "{tool} took {:?}",
            started.elapsed()
        );
    }
    let status = r.status();
    assert!(!status.contains(", 0 withheld"), "{status}");
    r.assert_alive();
}

/// The control file drives the `saw-fake-bench` binary: each line is a
/// fault, answered in `control.log`; a bad line is an error and changes
/// nothing; `quit` stops the process.
#[test]
fn the_control_file_drives_the_fake_bench_binary() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let dir = std::env::temp_dir().join(format!("sbfake-ctl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut child = Command::new(env!("CARGO_BIN_EXE_saw-fake-bench"))
        .arg("--dir")
        .arg(&dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn saw-fake-bench");
    let mut first = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    assert_eq!(
        first.trim(),
        format!(
            "ready: saw-bench --config {0}/bench.toml --state-dir {0}/state",
            dir.display()
        )
    );
    let meter = dir.join("dev/meter");
    assert!(is_char_device(&meter));
    let control = dir.join("control");
    let log = dir.join("control.log");
    let send = |line: &str| {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&control)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    };
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            sleep(25);
        }
    };
    let logged = |text: &str| {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains(text)
    };
    send("meter unplug");
    wait("the unplug", &|| std::fs::symlink_metadata(&meter).is_err());
    assert!(logged("ok meter unplug"));
    send("meter replug");
    wait("the replug", &|| is_char_device(&meter));
    send("meter explode");
    wait("the refusal", &|| logged("error meter explode"));
    assert!(is_char_device(&meter), "a bad line changes nothing");
    send("sysfs vanish sys/class/hwmon/hwmon3");
    wait("the vanish", &|| {
        !dir.join("sys/class/hwmon/hwmon3").exists()
    });
    send("sysfs restore sys/class/hwmon/hwmon3");
    wait("the restore", &|| {
        dir.join("sys/class/hwmon/hwmon3/name").exists()
    });
    send("quit");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "saw-fake-bench did not quit");
        sleep(25);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
