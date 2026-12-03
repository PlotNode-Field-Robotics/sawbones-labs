//! A streaming decoder for the LD2410C report stream.

use crate::frame::{declared_total, parse_frame, FrameError, Report, HEADER, MAX_FRAME_LEN};

/// Turns a byte stream into reports.
///
/// Push bytes as they arrive, in chunks of any size. The decoder:
///
/// - drops junk until it sees the four-byte header;
/// - waits for as many bytes as the length field declares (at most
///   [`MAX_FRAME_LEN`] in total), then validates the whole frame;
/// - on a bad frame, reports the error, then rescans from the byte after the
///   bad header, so a good frame that begins inside the bad one, or right
///   after junk, is never lost;
/// - never holds more than [`MAX_FRAME_LEN`] bytes.
///
/// It reports an error for a header followed by an unusable length or a frame
/// that fails validation. Bytes with no header in them are junk and produce
/// no item; [`Decoder::discarded_bytes`] counts them.
#[derive(Debug, Clone)]
pub struct Decoder {
    buf: Vec<u8>,
    discarded: u64,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    /// An empty decoder.
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(MAX_FRAME_LEN),
            discarded: 0,
        }
    }

    /// Bytes thrown away as junk since this decoder was made (saturating).
    pub fn discarded_bytes(&self) -> u64 {
        self.discarded
    }

    /// Bytes held while waiting for the rest of a frame. Never above
    /// [`MAX_FRAME_LEN`].
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    /// Forgets any partly received frame (after a reconnect, say).
    pub fn reset(&mut self) {
        self.discarded = self.discarded.saturating_add(self.buf.len() as u64);
        self.buf.clear();
    }

    /// Adds received bytes and returns every complete frame, good or bad, in
    /// order. At most one item per four input bytes plus one.
    pub fn push(&mut self, mut bytes: &[u8]) -> Vec<Result<Report, FrameError>> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let room = MAX_FRAME_LEN.saturating_sub(self.buf.len());
            if room == 0 {
                // Cannot happen (a full buffer always resolves), but a
                // stuck loop is worse than a dropped byte.
                self.discard(1);
                continue;
            }
            let take = room.min(bytes.len());
            let (now, later) = bytes.split_at(take);
            self.buf.extend_from_slice(now);
            bytes = later;
            self.drain(&mut out);
        }
        out
    }

    fn discard(&mut self, n: usize) {
        let n = n.min(self.buf.len());
        self.buf.drain(..n);
        self.discarded = self.discarded.saturating_add(n as u64);
    }

    fn drain(&mut self, out: &mut Vec<Result<Report, FrameError>>) {
        loop {
            match find_header(&self.buf) {
                Some(0) => {}
                Some(i) => {
                    self.discard(i);
                }
                None => {
                    // Keep a tail that could be the start of a header.
                    let keep = header_prefix_suffix_len(&self.buf);
                    let drop = self.buf.len() - keep;
                    self.discard(drop);
                    return;
                }
            }
            let total = match declared_total(&self.buf) {
                Ok(total) => total,
                Err(FrameError::Truncated) => return,
                Err(e) => {
                    out.push(Err(e));
                    self.discard(1);
                    continue;
                }
            };
            if self.buf.len() < total {
                return;
            }
            let result = parse_frame(self.buf.get(..total).unwrap_or(&[]));
            match result {
                Ok(report) => {
                    out.push(Ok(report));
                    // A good frame is not junk: drop it without counting.
                    self.buf.drain(..total);
                }
                Err(e) => {
                    out.push(Err(e));
                    self.discard(1);
                }
            }
        }
    }
}

fn find_header(buf: &[u8]) -> Option<usize> {
    buf.windows(HEADER.len()).position(|w| w == HEADER)
}

/// Length of the longest suffix of `buf` that is a proper prefix of the
/// header (0 to 3).
fn header_prefix_suffix_len(buf: &[u8]) -> usize {
    (1..HEADER.len())
        .rev()
        .find(|&n| {
            buf.len() >= n
                && buf
                    .get(buf.len() - n..)
                    .is_some_and(|tail| tail == &HEADER[..n])
        })
        .unwrap_or(0)
}
