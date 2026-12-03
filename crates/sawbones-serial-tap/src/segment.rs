//! Splitting a capture into frames: by idle gap, then by length and CRC.
//!
//! # Timestamps are coarse
//!
//! A chunk's time is when the host's read returned, not when its bytes were
//! on the wire. A USB serial adapter holds received bytes until its buffer
//! fills or its latency timer runs out (16 ms is a common default for FTDI
//! chips under Linux; to verify on the bench adapter, through the port's
//! `latency_timer` attribute in sysfs). At 9600 baud a Modbus RTU frame gap
//! (3.5 characters) is about 3.6 ms, well under that timer. So:
//!
//! - two frames often arrive in one chunk with no gap between them;
//! - one long frame can arrive in several chunks about 16 ms apart, which
//!   is wider than 3.5 characters, so [`IdleGap::ModbusT35`] would cut it in
//!   two.
//!
//! The length-and-CRC scan therefore does the real work, and the idle gap is
//! [`IdleGap::Off`] by default. A gap is useful only as a coarse split
//! (well above the latency timer) between polling rounds, or with an
//! adapter whose timing has been checked.

use sawbones_reading::UtcNanos;

use crate::capture::Capture;
use crate::scan::{FrameForm, FrameProtocol, FrameScanner, Protocols, ScanEvent};

/// When a pause between chunks starts a new burst. Frames never span a
/// burst boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleGap {
    /// No splitting by time: the whole capture is one burst.
    Off,
    /// The Modbus RTU frame gap (3.5 characters) for the capture's line
    /// settings. See the module documentation before using it with a USB
    /// adapter.
    ModbusT35,
    /// A gap of at least this many nanoseconds.
    Nanos(u64),
}

/// How to segment a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentConfig {
    /// The idle-gap rule.
    pub idle_gap: IdleGap,
    /// Which framings to look for.
    pub protocols: Protocols,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        Self {
            idle_gap: IdleGap::Off,
            protocols: Protocols::ALL,
        }
    }
}

/// A CRC-valid frame found in a capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Offset of the first byte in the capture's byte stream.
    pub offset: u64,
    /// Time of the chunk that held the first byte.
    pub first_at: UtcNanos,
    /// Time of the chunk that held the last byte: when the frame was
    /// complete at this host.
    pub last_at: UtcNanos,
    /// The framing.
    pub protocol: FrameProtocol,
    /// The shape it matched.
    pub form: FrameForm,
    /// The bytes, CRC included.
    pub bytes: Vec<u8>,
}

/// A run of bytes in no frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnframedRun {
    /// Offset of the first byte.
    pub offset: u64,
    /// Number of bytes.
    pub len: u64,
    /// Time of the chunk that held the first byte.
    pub at: UtcNanos,
}

/// The result of segmenting a capture.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Segmentation {
    /// Frames, in order.
    pub frames: Vec<Frame>,
    /// Unframed runs, in order.
    pub unframed: Vec<UnframedRun>,
    /// Bytes in the capture.
    pub total_bytes: u64,
    /// Bytes inside frames.
    pub framed_bytes: u64,
    /// Bursts the idle gap made (1 for a non-empty capture with the gap
    /// off; 0 for an empty capture).
    pub bursts: u64,
}

/// Segments a capture. Pure; reads no clock.
pub fn segment(capture: &Capture, config: &SegmentConfig) -> Segmentation {
    let gap = match config.idle_gap {
        IdleGap::Off => None,
        IdleGap::ModbusT35 => Some(capture.header.line_settings.modbus_t35_nanos()),
        IdleGap::Nanos(n) => Some(n),
    };
    let stream = capture.bytes();
    // Offset at which each chunk starts, for mapping offsets to times.
    let mut starts = Vec::with_capacity(capture.chunks.len());
    let mut offset = 0u64;
    for c in &capture.chunks {
        starts.push(offset);
        offset += c.bytes.len() as u64;
    }
    // `None` only for an empty capture, which has no frames to time.
    let time_at = |off: u64| -> Option<UtcNanos> {
        let i = starts.partition_point(|&s| s <= off).saturating_sub(1);
        capture.chunks.get(i).map(|c| c.received_at)
    };

    let mut seg = Segmentation {
        total_bytes: offset,
        ..Segmentation::default()
    };
    let mut scanner = FrameScanner::new(config.protocols);
    let mut events = Vec::new();
    let mut prev_at: Option<UtcNanos> = None;
    for c in &capture.chunks {
        let new_burst = match (prev_at, gap) {
            (None, _) => true,
            (Some(p), Some(g)) => c.received_at.nanos_since(p) >= g as i64,
            (Some(_), None) => false,
        };
        if new_burst {
            scanner.finish(&mut events);
            seg.bursts += 1;
        }
        scanner.push(&c.bytes, &mut events);
        prev_at = Some(c.received_at);
    }
    scanner.finish(&mut events);

    for e in events {
        match e {
            ScanEvent::Frame(f) => {
                // The scanner reports only offsets inside the stream it was
                // fed, so all three lookups succeed; if one ever did not,
                // the frame is left out rather than invented.
                let start = usize::try_from(f.offset).unwrap_or(usize::MAX);
                let end = start.saturating_add(f.len);
                let last = f.offset.saturating_add((f.len as u64).saturating_sub(1));
                let (Some(first_at), Some(last_at), Some(bytes)) =
                    (time_at(f.offset), time_at(last), stream.get(start..end))
                else {
                    continue;
                };
                seg.framed_bytes += f.len as u64;
                seg.frames.push(Frame {
                    offset: f.offset,
                    first_at,
                    last_at,
                    protocol: f.protocol,
                    form: f.form,
                    bytes: bytes.to_vec(),
                });
            }
            ScanEvent::Unframed { offset, len } => {
                if let Some(at) = time_at(offset) {
                    seg.unframed.push(UnframedRun { offset, len, at });
                }
            }
        }
    }
    seg
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::capture::{CaptureHeader, Chunk};
    use crate::line::LineSettings;
    use crate::synthetic;
    use sawbones_reading::Ident;

    const MS: i64 = 1_000_000;

    fn capture(chunks: Vec<(i64, Vec<u8>)>) -> Capture {
        Capture {
            header: CaptureHeader {
                label: Ident::new("synthetic-test").unwrap(),
                line_settings: LineSettings::common_9600_8n1(),
                clock_uncertainty_ns: 0,
            },
            chunks: chunks
                .into_iter()
                .map(|(t, bytes)| Chunk {
                    received_at: UtcNanos::from_unix_nanos(t),
                    bytes,
                })
                .collect(),
        }
    }

    #[test]
    fn a_frame_split_across_chunks_is_found_whole_with_both_times() {
        let words: Vec<u16> = (0..20).collect();
        let resp = synthetic::rtu_read_response(1, 0x03, &words);
        let c = capture(vec![
            (100 * MS, resp[..10].to_vec()),
            (116 * MS, resp[10..30].to_vec()),
            (132 * MS, resp[30..].to_vec()),
        ]);
        let s = segment(&c, &SegmentConfig::default());
        assert_eq!(s.frames.len(), 1);
        let f = &s.frames[0];
        assert_eq!(f.bytes, resp);
        assert_eq!(f.form, FrameForm::RtuResponse);
        assert_eq!(f.first_at.as_unix_nanos(), 100 * MS);
        assert_eq!(f.last_at.as_unix_nanos(), 132 * MS);
        assert_eq!((s.total_bytes, s.framed_bytes, s.bursts), (45, 45, 1));
        assert!(s.unframed.is_empty());
    }

    #[test]
    fn two_frames_in_one_chunk_are_both_found() {
        let mut both = synthetic::rtu_read_request(1, 0x03, 100, 2);
        both.extend(synthetic::rtu_read_response(1, 0x03, &[0, 0]));
        let c = capture(vec![(5 * MS, both)]);
        let s = segment(&c, &SegmentConfig::default());
        let forms: Vec<_> = s.frames.iter().map(|f| (f.offset, f.form)).collect();
        assert_eq!(
            forms,
            [(0, FrameForm::RtuRequest), (8, FrameForm::RtuResponse)]
        );
        assert!(s.frames.iter().all(|f| f.first_at == f.last_at));
    }

    #[test]
    fn the_t35_gap_cuts_a_usb_batched_frame_and_off_does_not() {
        // The documented hazard: 16 ms between pieces is wider than t3.5.
        let words: Vec<u16> = (0..20).collect();
        let resp = synthetic::rtu_read_response(1, 0x03, &words);
        let c = capture(vec![
            (0, resp[..20].to_vec()),
            (16 * MS, resp[20..].to_vec()),
        ]);
        let off = segment(&c, &SegmentConfig::default());
        assert_eq!(off.frames.len(), 1);
        let t35 = segment(
            &c,
            &SegmentConfig {
                idle_gap: IdleGap::ModbusT35,
                ..SegmentConfig::default()
            },
        );
        assert_eq!((t35.frames.len(), t35.bursts, t35.framed_bytes), (0, 2, 0));
        assert_eq!(t35.unframed.len(), 2);
        assert_eq!(t35.unframed[1].at.as_unix_nanos(), 16 * MS);
    }

    #[test]
    fn a_coarse_gap_separates_bursts_and_keeps_frames() {
        let req = synthetic::rtu_read_request(1, 0x03, 0, 1);
        // A truncated frame at the end of one burst must not swallow the
        // start of the next.
        let c = capture(vec![
            (0, req[..5].to_vec()),
            (500 * MS, req.clone()),
            (500 * MS + 100, req.clone()),
        ]);
        let cfg = SegmentConfig {
            idle_gap: IdleGap::Nanos(200 * MS as u64),
            ..SegmentConfig::default()
        };
        let s = segment(&c, &cfg);
        assert_eq!(s.bursts, 2);
        assert_eq!(
            s.frames.iter().map(|f| f.offset).collect::<Vec<_>>(),
            [5, 13]
        );
        assert_eq!(
            s.unframed,
            [UnframedRun {
                offset: 0,
                len: 5,
                at: UtcNanos::from_unix_nanos(0)
            }]
        );
        // A gap exactly at the threshold splits; one nanosecond less does not.
        let c = capture(vec![(0, req[..4].to_vec()), (1_000, req[4..].to_vec())]);
        let at = |n| {
            segment(
                &c,
                &SegmentConfig {
                    idle_gap: IdleGap::Nanos(n),
                    ..cfg
                },
            )
        };
        assert_eq!(at(1_000).frames.len(), 0);
        assert_eq!(at(1_001).frames.len(), 1);
    }

    #[test]
    fn an_empty_capture_has_nothing() {
        let s = segment(&capture(vec![]), &SegmentConfig::default());
        assert_eq!(s, Segmentation::default());
    }
}
