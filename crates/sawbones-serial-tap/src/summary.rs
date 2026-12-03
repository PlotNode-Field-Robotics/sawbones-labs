//! A typed summary of the traffic in a capture.
//!
//! Counts only: who talks, which function codes, how requests fared and how
//! often each poll repeats. No register meanings, and no outside text.
//!
//! A Modbus RTU master has no address on the wire, so "who talks" lists the
//! unit addresses seen. Whether two masters share the line (Solar Assistant
//! and another poller, issue #261) cannot be read from addresses alone; the
//! poll series give a hint (the same poll at two interleaved periods), and
//! deciding it is left to the host.

use std::collections::BTreeMap;

use sawbones_reading::UtcNanos;
use serde::Serialize;

use crate::capture::Capture;
use crate::jbd::JbdFrame;
use crate::modbus::{classify, pair, ExchangeOutcome, RtuKind};
use crate::scan::FrameProtocol;
use crate::segment::{segment, Frame, SegmentConfig, Segmentation};

/// Frames seen from or to one address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct UnitTraffic {
    /// The framing.
    pub protocol: Option<FrameProtocol>,
    /// The address.
    pub address: u8,
    /// Requests to it.
    pub requests: u64,
    /// Normal responses from it.
    pub responses: u64,
    /// Exception responses from it.
    pub exceptions: u64,
    /// Frames whose role the shape alone does not settle.
    pub undecided: u64,
}

/// Frames with one function code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FunctionCount {
    /// The framing.
    pub protocol: FrameProtocol,
    /// Function code, without the exception bit.
    pub function: u8,
    /// Frames.
    pub frames: u64,
}

/// How requests fared, from [`crate::modbus::pair`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ExchangeCounts {
    /// Answered normally.
    pub answered: u64,
    /// Answered with an exception.
    pub exceptions: u64,
    /// Not answered.
    pub no_response: u64,
    /// Responses with no request heard.
    pub response_without_request: u64,
    /// Broadcast requests.
    pub broadcast: u64,
}

/// Interval statistics, in nanoseconds of host time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Period {
    /// Median interval (the lower middle value for an even count).
    pub median_ns: i64,
    /// Shortest interval.
    pub min_ns: i64,
    /// Longest interval.
    pub max_ns: i64,
}

/// One repeating poll: the same request (or, on a one-sided tap, the same
/// shape of response) seen more than once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PollSeries {
    /// The framing.
    pub protocol: FrameProtocol,
    /// Unit or pack address.
    pub address: u8,
    /// Function code.
    pub function: u8,
    /// First register, if the frames carry one.
    pub start: Option<u16>,
    /// Quantity (requests), byte count (responses heard alone) or end
    /// address (JBD).
    pub size: Option<u16>,
    /// Whether the series is built from requests (`true`) or from
    /// responses heard without their requests.
    pub from_requests: bool,
    /// Times seen.
    pub count: u64,
    /// Interval between sightings; `None` for a single sighting.
    pub period: Option<Period>,
}

/// The whole summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrafficSummary {
    /// First chunk time, if any.
    pub first_at: Option<UtcNanos>,
    /// Last chunk time, if any.
    pub last_at: Option<UtcNanos>,
    /// Bytes in the capture.
    pub total_bytes: u64,
    /// Bytes in CRC-valid frames.
    pub framed_bytes: u64,
    /// Bytes in no frame.
    pub unframed_bytes: u64,
    /// Modbus RTU frames.
    pub rtu_frames: u64,
    /// JBD frames.
    pub jbd_frames: u64,
    /// Whether any request was heard.
    pub requests_heard: bool,
    /// Whether any response was heard.
    pub responses_heard: bool,
    /// Per address, sorted by framing then address.
    pub units: Vec<UnitTraffic>,
    /// Per function code, sorted.
    pub functions: Vec<FunctionCount>,
    /// Modbus request outcomes.
    pub exchanges: ExchangeCounts,
    /// Repeating polls, sorted by framing, address, function, start, size.
    pub polls: Vec<PollSeries>,
}

type PollKey = (FrameProtocol, u8, u8, Option<u16>, Option<u16>, bool);

fn period(times: &[UtcNanos]) -> Option<Period> {
    let mut gaps: Vec<i64> = times
        .windows(2)
        .filter_map(|w| match w {
            [a, b] => Some(b.nanos_since(*a)),
            _ => None,
        })
        .collect();
    gaps.sort_unstable();
    // Empty `gaps` (fewer than two times) makes `first` fail: no period.
    let min_ns = *gaps.first()?;
    let max_ns = *gaps.last()?;
    let median_ns = *gaps.get((gaps.len() - 1) / 2)?;
    Some(Period {
        median_ns,
        min_ns,
        max_ns,
    })
}

/// Summarises a capture. Pure; reads no clock.
pub fn summarise(capture: &Capture, config: &SegmentConfig) -> TrafficSummary {
    summarise_segmentation(capture, &segment(capture, config))
}

/// Summarises a capture already segmented.
pub fn summarise_segmentation(capture: &Capture, seg: &Segmentation) -> TrafficSummary {
    let frames: &[Frame] = &seg.frames;
    let mut units: BTreeMap<(FrameProtocol, u8), UnitTraffic> = BTreeMap::new();
    let mut functions: BTreeMap<(FrameProtocol, u8), u64> = BTreeMap::new();
    let mut polls: BTreeMap<PollKey, Vec<UtcNanos>> = BTreeMap::new();
    let mut sum = TrafficSummary {
        first_at: capture.chunks.first().map(|c| c.received_at),
        last_at: capture.chunks.last().map(|c| c.received_at),
        total_bytes: seg.total_bytes,
        framed_bytes: seg.framed_bytes,
        unframed_bytes: seg.total_bytes - seg.framed_bytes,
        rtu_frames: 0,
        jbd_frames: 0,
        requests_heard: false,
        responses_heard: false,
        units: Vec::new(),
        functions: Vec::new(),
        exchanges: ExchangeCounts::default(),
        polls: Vec::new(),
    };

    for f in frames {
        let unit_entry = |units: &mut BTreeMap<_, UnitTraffic>, address| {
            *units.entry((f.protocol, address)).or_insert(UnitTraffic {
                protocol: Some(f.protocol),
                address,
                ..UnitTraffic::default()
            })
        };
        match f.protocol {
            FrameProtocol::ModbusRtu => {
                sum.rtu_frames += 1;
                let Some(c) = classify(f) else { continue };
                *functions.entry((f.protocol, c.function)).or_insert(0) += 1;
                let mut u = unit_entry(&mut units, c.address);
                match c.kind {
                    RtuKind::Request => {
                        u.requests += 1;
                        sum.requests_heard = true;
                    }
                    RtuKind::Response => {
                        u.responses += 1;
                        sum.responses_heard = true;
                    }
                    RtuKind::Exception => {
                        u.exceptions += 1;
                        sum.responses_heard = true;
                    }
                    RtuKind::RequestOrResponse => u.undecided += 1,
                }
                units.insert((f.protocol, c.address), u);
                if c.kind == RtuKind::Request {
                    polls
                        .entry((f.protocol, c.address, c.function, c.start, c.quantity, true))
                        .or_default()
                        .push(f.last_at);
                }
            }
            FrameProtocol::JbdUp => {
                sum.jbd_frames += 1;
                let Ok(j) = JbdFrame::parse(&f.bytes) else {
                    continue;
                };
                *functions.entry((f.protocol, j.function)).or_insert(0) += 1;
                let mut u = unit_entry(&mut units, j.address);
                if j.looks_like_read_request() {
                    u.requests += 1;
                    sum.requests_heard = true;
                    polls
                        .entry((
                            f.protocol,
                            j.address,
                            j.function,
                            Some(j.start),
                            Some(j.end),
                            true,
                        ))
                        .or_default()
                        .push(f.last_at);
                } else {
                    u.undecided += 1;
                }
                units.insert((f.protocol, j.address), u);
            }
        }
    }

    for e in pair(frames) {
        let c = &mut sum.exchanges;
        match e.outcome {
            ExchangeOutcome::Answered => c.answered += 1,
            ExchangeOutcome::Exception(_) => c.exceptions += 1,
            ExchangeOutcome::NoResponse => c.no_response += 1,
            ExchangeOutcome::Broadcast => c.broadcast += 1,
            ExchangeOutcome::ResponseWithoutRequest => {
                c.response_without_request += 1;
                // Heard alone: track the response shape as its own series.
                if let Some(frame) = e.response.and_then(|i| frames.get(i)) {
                    if let Some(r) = classify(frame) {
                        let size = r.byte_count.map(u16::from);
                        polls
                            .entry((
                                FrameProtocol::ModbusRtu,
                                r.address,
                                r.function,
                                r.start,
                                size,
                                false,
                            ))
                            .or_default()
                            .push(frame.last_at);
                    }
                }
            }
        }
    }

    sum.units = units.into_values().collect();
    sum.functions = functions
        .into_iter()
        .map(|((protocol, function), frames)| FunctionCount {
            protocol,
            function,
            frames,
        })
        .collect();
    sum.polls = polls
        .into_iter()
        .map(
            |((protocol, address, function, start, size, from_requests), times)| PollSeries {
                protocol,
                address,
                function,
                start,
                size,
                from_requests,
                count: times.len() as u64,
                period: period(&times),
            },
        )
        .collect();
    sum
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::synthetic;

    const MS: i64 = 1_000_000;

    #[test]
    fn summarises_the_eg4_fixture() {
        let s = summarise(&synthetic::fixture_eg4_rs485(), &SegmentConfig::default());
        // 12 rounds: 12 + 12 requests, 10 good long responses (one missing,
        // one corrupted), 11 short responses and 1 exception.
        assert_eq!(s.rtu_frames, 12 + 12 + 10 + 11 + 1);
        assert_eq!(s.jbd_frames, 0);
        assert!(s.requests_heard && s.responses_heard);
        assert_eq!(
            s.units,
            [UnitTraffic {
                protocol: Some(FrameProtocol::ModbusRtu),
                address: 1,
                requests: 24,
                responses: 21,
                exceptions: 1,
                undecided: 0
            }]
        );
        assert_eq!(
            s.functions,
            [FunctionCount {
                protocol: FrameProtocol::ModbusRtu,
                function: 0x03,
                frames: 46
            }]
        );
        assert_eq!(
            s.exchanges,
            ExchangeCounts {
                answered: 21,
                exceptions: 1,
                no_response: 2,
                response_without_request: 0,
                broadcast: 0
            }
        );
        assert_eq!(s.polls.len(), 2);
        let p = s.polls[1];
        assert_eq!(
            (p.address, p.function, p.start, p.size, p.count),
            (1, 3, Some(201), Some(34), 12)
        );
        assert_eq!(
            p.period,
            Some(Period {
                median_ns: 1_000 * MS,
                min_ns: 1_000 * MS,
                max_ns: 1_000 * MS
            })
        );
        assert_eq!(s.polls[0].start, Some(100));
        // The noise and the corrupted response are the unframed bytes.
        assert_eq!(s.unframed_bytes, 3 + 73);
        assert_eq!(s.framed_bytes + s.unframed_bytes, s.total_bytes);
        assert!(s.first_at < s.last_at);
    }

    #[test]
    fn summarises_the_jbd_fixture() {
        let s = summarise(&synthetic::fixture_jbd_rs485(), &SegmentConfig::default());
        assert_eq!((s.rtu_frames, s.jbd_frames), (0, 15));
        assert_eq!(s.units.len(), 2);
        assert_eq!((s.units[0].requests, s.units[0].undecided), (5, 5));
        assert_eq!((s.units[1].requests, s.units[1].undecided), (5, 0));
        assert_eq!(s.polls.len(), 2);
        assert!(s
            .polls
            .iter()
            .all(|p| p.count == 5 && p.period.map(|x| x.median_ns) == Some(2_000 * MS)));
        assert_eq!(s.exchanges, ExchangeCounts::default());
        assert_eq!(s.unframed_bytes, 0);
    }

    #[test]
    fn a_one_sided_tap_builds_series_from_responses() {
        use crate::capture::{CaptureHeader, Chunk};
        let mut chunks = Vec::new();
        for (i, gap) in [0i64, 900, 1_000, 1_100]
            .iter()
            .scan(0, |t, g| {
                *t += g;
                Some(*t)
            })
            .enumerate()
        {
            chunks.push(Chunk {
                received_at: UtcNanos::from_unix_nanos(gap * MS),
                bytes: synthetic::rtu_read_response(1, 3, &[i as u16, 2]),
            });
        }
        let cap = Capture {
            header: CaptureHeader {
                label: sawbones_reading::Ident::new("synthetic-one-sided").unwrap(),
                line_settings: crate::line::LineSettings::common_9600_8n1(),
                clock_uncertainty_ns: 0,
            },
            chunks,
        };
        let s = summarise(&cap, &SegmentConfig::default());
        assert!(!s.requests_heard && s.responses_heard);
        assert_eq!(s.exchanges.response_without_request, 4);
        assert_eq!(s.polls.len(), 1);
        let p = s.polls[0];
        assert!(!p.from_requests);
        assert_eq!((p.size, p.count), (Some(4), 4));
        assert_eq!(
            p.period,
            Some(Period {
                median_ns: 1_000 * MS,
                min_ns: 900 * MS,
                max_ns: 1_100 * MS
            })
        );
    }

    #[test]
    fn an_empty_capture_summarises_to_nothing() {
        let mut c = synthetic::fixture_jbd_rs485();
        c.chunks.clear();
        let s = summarise(&c, &SegmentConfig::default());
        assert_eq!(
            (s.total_bytes, s.first_at, s.units.len(), s.polls.len()),
            (0, None, 0, 0)
        );
        let json = serde_json::to_value(&s).unwrap();
        assert!(json.get("exchanges").is_some());
    }

    #[test]
    fn period_median_and_extremes() {
        let t = |v: &[i64]| {
            v.iter()
                .map(|&n| UtcNanos::from_unix_nanos(n))
                .collect::<Vec<_>>()
        };
        assert_eq!(period(&t(&[5])), None);
        assert_eq!(
            period(&t(&[0, 10, 30, 60])),
            Some(Period {
                median_ns: 20,
                min_ns: 10,
                max_ns: 30
            })
        );
        assert_eq!(
            period(&t(&[0, 10, 30])),
            Some(Period {
                median_ns: 10,
                min_ns: 10,
                max_ns: 20
            })
        );
    }
}
