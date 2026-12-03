//! Scoring line settings by how much of a capture decodes.
//!
//! A UART samples bytes at the baud rate it was opened with, so the bytes in
//! a capture already depend on that choice: a capture cannot be "re-read" at
//! another baud. To find the settings, the host captures a short while at
//! each candidate (9600, 19200, 2400 and so on), scores each capture here,
//! and keeps the settings whose capture is mostly CRC-valid frames. The
//! answer is found from the capture, not assumed.
//!
//! A wrong baud turns real traffic into noise, and noise almost never
//! passes a 16-bit CRC and the shape checks, so the gap between a right and
//! a wrong candidate is wide.

use serde::Serialize;

use crate::capture::Capture;
use crate::line::LineSettings;
use crate::segment::{segment, SegmentConfig};

/// How well one capture decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineScore {
    /// The settings the capture was made with.
    #[serde(serialize_with = "as_text")]
    pub line_settings: LineSettings,
    /// Bytes in the capture.
    pub total_bytes: u64,
    /// Bytes inside CRC-valid frames.
    pub framed_bytes: u64,
    /// CRC-valid frames.
    pub frames: u64,
    /// `framed_bytes` per thousand of `total_bytes`, rounded down; 0 for an
    /// empty capture.
    pub framed_permille: u16,
}

fn as_text<S: serde::Serializer>(l: &LineSettings, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&l.to_string())
}

/// Scores one capture.
pub fn score(capture: &Capture, config: &SegmentConfig) -> LineScore {
    let s = segment(capture, config);
    let framed_permille = if s.total_bytes == 0 {
        0
    } else {
        // At most 1000, so the cast cannot truncate.
        (u128::from(s.framed_bytes) * 1000 / u128::from(s.total_bytes)) as u16
    };
    LineScore {
        line_settings: capture.header.line_settings,
        total_bytes: s.total_bytes,
        framed_bytes: s.framed_bytes,
        frames: s.frames.len() as u64,
        framed_permille,
    }
}

/// What a set of scores must show before settings are picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickRule {
    /// Fewest CRC-valid frames.
    pub min_frames: u64,
    /// Lowest `framed_permille`.
    pub min_permille: u16,
}

impl Default for PickRule {
    /// Three frames and 800 per thousand: some noise at the edges of a
    /// capture (a frame cut by the start or end) is expected.
    fn default() -> Self {
        Self {
            min_frames: 3,
            min_permille: 800,
        }
    }
}

/// The outcome of picking settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "line_settings")]
pub enum Pick {
    /// One candidate clearly decodes.
    Found(#[serde(serialize_with = "as_text")] LineSettings),
    /// No candidate meets the rule.
    NoneDecodes,
    /// More than one different candidate meets the rule with the same best
    /// score. Capture longer.
    Tie,
}

/// Picks the best-scoring settings that meet `rule`: highest
/// `framed_permille`, then most frames.
pub fn pick(scores: &[LineScore], rule: PickRule) -> Pick {
    let mut ok: Vec<&LineScore> = scores
        .iter()
        .filter(|s| s.frames >= rule.min_frames && s.framed_permille >= rule.min_permille)
        .collect();
    ok.sort_by_key(|s| std::cmp::Reverse((s.framed_permille, s.frames)));
    match ok[..] {
        [] => Pick::NoneDecodes,
        [best, ref rest @ ..] => {
            let tied = rest.iter().any(|s| {
                (s.framed_permille, s.frames) == (best.framed_permille, best.frames)
                    && s.line_settings != best.line_settings
            });
            if tied {
                Pick::Tie
            } else {
                Pick::Found(best.line_settings)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureHeader, Chunk};
    use crate::synthetic;
    use sawbones_reading::{Ident, UtcNanos};

    fn capture_of(line: &str, bytes: Vec<u8>) -> Capture {
        Capture {
            header: CaptureHeader {
                label: Ident::new("synthetic-score").unwrap(),
                line_settings: line.parse().unwrap(),
                clock_uncertainty_ns: 0,
            },
            chunks: bytes
                .chunks(64)
                .map(|b| Chunk {
                    received_at: UtcNanos::from_unix_nanos(0),
                    bytes: b.to_vec(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_correct_capture_scores_high_and_garbage_scores_near_zero() {
        let good = synthetic::fixture_eg4_rs485();
        let s = score(&good, &SegmentConfig::default());
        // The fixture holds a corrupted response and some noise on purpose.
        assert!(s.framed_permille >= 900, "{s:?}");
        assert!(s.frames >= 40);
        assert_eq!(s.total_bytes, good.total_bytes());

        let bad = capture_of(
            "19200-8N1",
            synthetic::noise(good.total_bytes() as usize, 7),
        );
        let b = score(&bad, &SegmentConfig::default());
        assert!(b.framed_permille <= 20, "{b:?}");

        let mut renamed = good.clone();
        renamed.header.line_settings = "2400-8N1".parse().unwrap();
        let tiny = capture_of("4800-8N1", synthetic::rtu_read_request(1, 3, 0, 1));
        let scores = [b, s, score(&tiny, &SegmentConfig::default())];
        assert_eq!(
            pick(&scores, PickRule::default()),
            Pick::Found(LineSettings::common_9600_8n1())
        );
        // The tiny capture is all frame, but one frame is not enough.
        assert_eq!(pick(&scores[2..], PickRule::default()), Pick::NoneDecodes);
        // The same score under two settings is a tie.
        let r = score(&renamed, &SegmentConfig::default());
        assert_eq!(pick(&[s, r], PickRule::default()), Pick::Tie);
        // The same settings twice is not.
        assert_eq!(
            pick(&[s, s], PickRule::default()),
            Pick::Found(LineSettings::common_9600_8n1())
        );
    }

    #[test]
    fn edge_cases() {
        let empty = capture_of("9600-8N1", vec![]);
        let e = score(&empty, &SegmentConfig::default());
        assert_eq!((e.total_bytes, e.framed_permille), (0, 0));
        assert_eq!(pick(&[], PickRule::default()), Pick::NoneDecodes);
        let one = capture_of("9600-8N1", synthetic::rtu_read_request(1, 3, 0, 1));
        let o = score(&one, &SegmentConfig::default());
        assert_eq!(o.framed_permille, 1000);
        let rule = PickRule {
            min_frames: 1,
            min_permille: 1000,
        };
        assert_eq!(
            pick(&[o], rule),
            Pick::Found(LineSettings::common_9600_8n1())
        );
        let mut half = synthetic::rtu_read_request(1, 3, 0, 1);
        half.extend([0xff; 8]);
        let h = score(&capture_of("9600-8N1", half), &SegmentConfig::default());
        assert_eq!(h.framed_permille, 500);
        assert_eq!(pick(&[h], rule), Pick::NoneDecodes);
        assert_eq!(
            pick(
                &[h],
                PickRule {
                    min_frames: 1,
                    min_permille: 500
                }
            ),
            Pick::Found(LineSettings::common_9600_8n1())
        );
        // More frames wins at the same ratio.
        let two = {
            let mut b = synthetic::rtu_read_request(1, 3, 0, 1);
            b.extend(synthetic::rtu_read_request(1, 3, 0, 1));
            score(&capture_of("19200-8N1", b), &SegmentConfig::default())
        };
        assert_eq!(
            pick(&[o, two], rule),
            Pick::Found("19200-8N1".parse().unwrap())
        );
        assert_eq!(
            serde_json::to_string(&Pick::Found(LineSettings::common_9600_8n1())).unwrap(),
            r#"{"kind":"found","line_settings":"9600-8N1"}"#
        );
    }
}
