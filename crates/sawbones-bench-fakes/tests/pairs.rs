//! Cross-checked pairs on the real clock (issue #346).
//!
//! The real `saw-bench --config` runs against the fakes with the system
//! clock. The simulated bench uses a manual clock that cannot move during a
//! tick, which is why only this path showed the fault.
//!
//! The rule under test is unchanged: a reading is Measured only when a second,
//! independent instrument agrees and both were sampled close enough in time
//! and recently enough.

#![cfg(target_os = "linux")]

mod common;

use std::time::{Duration, Instant};

use common::Rig;

/// The `checks: A agree, D disagree, N not comparable` counts of pair `name`.
fn counts(crosscheck: &str, name: &str) -> (u64, u64, u64) {
    let line = crosscheck
        .lines()
        .find(|l| l.trim_start().starts_with(&format!("pair {name}:")))
        .unwrap_or_else(|| panic!("no pair {name} in\n{crosscheck}"));
    let tail = line.split("checks: ").nth(1).expect("a checks field");
    let mut n = tail
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().unwrap());
    (n.next().unwrap(), n.next().unwrap(), n.next().unwrap())
}

fn wait_for(what: &str, mut done: impl FnMut() -> Result<(), String>) {
    let deadline = Instant::now() + common::STATE_BOUND;
    loop {
        match done() {
            Ok(()) => return,
            Err(why) if Instant::now() > deadline => {
                panic!("{what}: {why}\n{}", common::bench_binary_note())
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// On the real clock, the meter and the power meter (two instruments, values
/// 5.0123 V and 5.012 V, well inside the tolerance) must agree, and the
/// readings of both must reach the measured tier. Before the fix every check
/// came back "not comparable" because the tick's `now` was older than the
/// readings it served.
#[test]
fn regression_346_two_agreeing_instruments_earn_measured_on_the_real_clock() {
    let mut r = Rig::start(200);
    for id in ["meter", "usbpower", "climate", "probe"] {
        r.wait_serving(id);
    }
    wait_for("the vbus pair agreeing", || {
        let (text, _) = r.call("crosscheck", serde_json::json!({}));
        let (agree, disagree, other) = counts(&text, "vbus");
        if agree >= 1 && disagree == 0 {
            Ok(())
        } else {
            Err(format!(
                "agree {agree}, disagree {disagree}, not comparable {other}\n{text}"
            ))
        }
    });
    // A window of checks after the first agreement. A stall of the runner
    // longer than the 2 s skew can make one check not comparable, and the
    // rule is right to refuse it, so one is tolerated; the bug gave zero
    // agreeing checks in any window and every check not comparable.
    let before = |r: &mut Rig| {
        let (text, _) = r.call("crosscheck", serde_json::json!({}));
        (counts(&text, "vbus"), counts(&text, "bench_temp"))
    };
    let first = before(&mut r);
    std::thread::sleep(Duration::from_millis(2500));
    let last = before(&mut r);
    for (name, a, b) in [("vbus", first.0, last.0), ("bench_temp", first.1, last.1)] {
        assert!(b.0 >= a.0 + 5, "{name}: agree {a:?} then {b:?}");
        assert_eq!(b.1, 0, "{name}: no disagreement: {a:?} then {b:?}");
        assert!(
            b.2 <= a.2 + 1,
            "{name}: not comparable grew {a:?} then {b:?}"
        );
    }
    wait_for("measured readings", || {
        let m = r.read("meter");
        let p = r.read("usbpower");
        let (a, b) = (m.line("meter/primary"), p.line("usbpower/vbus"));
        match (a, b) {
            (Some(a), Some(b)) if a.tier == "measured" && b.tier == "measured" => Ok(()),
            (a, b) => Err(format!("meter {a:?}, usbpower {b:?}")),
        }
    });
    r.assert_alive();
}

/// Measured must not stick on the real clock: when the meter goes quiet the
/// power meter's readings lose the measured tier, and when it answers again
/// they regain it. A silent instrument's old value never corroborates.
#[test]
fn regression_346_a_silent_partner_stops_the_measured_tier_on_the_real_clock() {
    let mut r = Rig::start(200);
    for id in ["meter", "usbpower"] {
        r.wait_serving(id);
    }
    let tier = |r: &mut Rig| r.read("usbpower").line("usbpower/vbus").map(|l| l.tier);
    wait_for("measured before the fault", || match tier(&mut r) {
        Some(t) if t == "measured" => Ok(()),
        t => Err(format!("{t:?}")),
    });
    r.inject("meter silence");
    wait_for("the measured tier to end", || match tier(&mut r) {
        Some(t) if t != "measured" => Ok(()),
        t => Err(format!("still {t:?}")),
    });
    // And it stays ended while the meter says nothing.
    std::thread::sleep(Duration::from_millis(1500));
    assert_ne!(tier(&mut r).as_deref(), Some("measured"));
    r.inject("meter resume");
    r.wait_serving("meter");
    wait_for("measured again", || match tier(&mut r) {
        Some(t) if t == "measured" => Ok(()),
        t => Err(format!("{t:?}")),
    });
    r.assert_alive();
}
