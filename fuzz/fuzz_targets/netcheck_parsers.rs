//! The network check parsers for tool output: `ethtool --cable-test --json`,
//! `iperf3 --json`, `iw` scan, `iw list` and `iw dev info` text, and
//! `ethtool -S`. Any output, from a run that succeeded or failed, gives an
//! outcome or a typed error, never a panic, and every list stays within its
//! cap.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sawbones_netcheck::cable::{parse_cable_test, CableTestOutcome, MAX_ENTRIES};
use sawbones_netcheck::counters::{parse_stats, StatsOutcome, MAX_COUNTERS, MAX_NAME_BYTES};
use sawbones_netcheck::iperf::parse_iperf;
use sawbones_netcheck::wifi::{
    parse_capabilities, parse_dev_info_wiphy, parse_survey, SurveyOutcome, MAX_BSS, MAX_MODES,
    MAX_WIPHYS,
};
use sawbones_netcheck::{Exit, RunOutput};

fuzz_target!(|data: &[u8]| {
    // First byte: low three bits pick the parser, the next two how the run
    // ended. The rest is stdout for a run that succeeded, or stderr (and
    // stdout) for one that did not.
    let Some((&head, body)) = data.split_first() else {
        return;
    };
    let exit = match (head >> 3) & 3 {
        0 => Exit::Code(0),
        1 => Exit::Code(1),
        2 => Exit::Signalled,
        _ => Exit::DeadlineExceeded,
    };
    let output = RunOutput {
        exit,
        stdout: body.to_vec(),
        stderr: if exit == Exit::Code(0) {
            Vec::new()
        } else {
            body.to_vec()
        },
    };
    match head & 7 {
        0 => {
            if let Ok(CableTestOutcome::Completed(report)) = parse_cable_test(&output) {
                assert!(!report.pairs.is_empty(), "a completed test has pairs");
                assert!(report.pairs.len() <= MAX_ENTRIES, "pair cap");
                let _ = report.all_ok();
                let _ = report.faulty();
            }
        }
        1 | 2 => {
            let _ = parse_iperf(&output, head & 7 == 2);
        }
        3 => {
            if let Ok(SurveyOutcome::Completed(survey)) = parse_survey(&output) {
                assert!(survey.bss.len() <= MAX_BSS, "BSS cap");
                let _ = survey.by_frequency();
            }
        }
        4 => {
            if let Ok(caps) = parse_capabilities(&output) {
                assert!(caps.wiphys.len() <= MAX_WIPHYS, "wiphy cap");
                for w in &caps.wiphys {
                    assert!(w.supported_modes.len() <= MAX_MODES, "mode cap");
                    assert!(w.software_modes.len() <= MAX_MODES, "mode cap");
                    let _ = w.monitor();
                }
            }
        }
        5 => {
            let _ = parse_dev_info_wiphy(&output);
        }
        _ => {
            if let Ok(StatsOutcome::Counters(counters)) = parse_stats(&output) {
                assert!(counters.len() <= MAX_COUNTERS, "counter cap");
                for (name, _) in counters.iter() {
                    assert!(
                        !name.is_empty() && name.len() <= MAX_NAME_BYTES,
                        "counter name cap"
                    );
                }
                let _ = counters.delta_since(&counters);
            }
        }
    }
});
