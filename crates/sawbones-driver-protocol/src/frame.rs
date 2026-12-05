//! Framing: a 4-byte big-endian length, then that many bytes of UTF-8 JSON.
//! A length over [`MAX_FRAME_BYTES`] is a protocol fault, found from the four
//! length bytes alone, before anything is allocated or read.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::Serialize;

/// Largest frame body, in bytes.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// Why a frame could not be read, written or decoded.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The length prefix is over [`MAX_FRAME_BYTES`].
    #[error("frame of {len} bytes is over the {MAX_FRAME_BYTES} byte limit")]
    TooLong {
        /// The length the prefix gave.
        len: u64,
    },
    /// A frame with no body.
    #[error("empty frame")]
    Empty,
    /// The stream ended inside a frame.
    #[error("stream ended inside a frame")]
    Truncated,
    /// The body is not UTF-8.
    #[error("frame body is not UTF-8")]
    NotUtf8,
    /// The body is not the JSON message expected (including an unknown field).
    #[error("frame body is not a valid message: {0}")]
    Json(String),
    /// An operating-system error on the pipe.
    #[error("pipe error: {0}")]
    Io(#[from] io::Error),
}

/// Decodes one frame body (without the length prefix) as `T`.
pub fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    if body.is_empty() {
        return Err(FrameError::Empty);
    }
    let text = std::str::from_utf8(body).map_err(|_| FrameError::NotUtf8)?;
    serde_json::from_str(text).map_err(|e| FrameError::Json(e.to_string()))
}

/// `msg` as one frame: the length prefix and the JSON body.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(msg).map_err(|e| FrameError::Json(e.to_string()))?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLong {
            len: body.len() as u64,
        });
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Writes `msg` as one frame and flushes.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> Result<(), FrameError> {
    let frame = encode_frame(msg)?;
    w.write_all(&frame)?;
    w.flush()?;
    Ok(())
}

/// Reads one frame body. `Ok(None)` is a clean end of stream between frames.
pub fn read_frame_bytes<R: Read>(r: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    let mut prefix = [0u8; 4];
    let mut got = 0;
    while got < prefix.len() {
        match r.read(&mut prefix[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let len = u32::from_be_bytes(prefix) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLong { len: len as u64 });
    }
    if len == 0 {
        return Err(FrameError::Empty);
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(e)
        }
    })?;
    Ok(Some(body))
}

/// Reads and decodes one message. `Ok(None)` is a clean end of stream.
pub fn read_frame<R: Read, T: DeserializeOwned>(r: &mut R) -> Result<Option<T>, FrameError> {
    match read_frame_bytes(r)? {
        Some(body) => decode_body(&body).map(Some),
        None => Ok(None),
    }
}

/// An incremental frame splitter for bytes that arrive in pieces. Holds at
/// most one frame's worth of bytes plus the prefix.
#[derive(Debug, Default)]
pub struct FrameBuffer {
    buf: Vec<u8>,
}

impl FrameBuffer {
    /// An empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds received bytes.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes held that are not yet a whole frame.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// The next whole frame body, `Ok(None)` if more bytes are needed. A too
    /// long or empty prefix is an error as soon as its four bytes are here.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLong { len: len as u64 });
        }
        if len == 0 {
            return Err(FrameError::Empty);
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let body = self.buf[4..4 + len].to_vec();
        self.buf.drain(..4 + len);
        Ok(Some(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{HostFrame, Request};

    fn sample() -> HostFrame {
        HostFrame::Request {
            id: 7,
            deadline_ms: 500,
            body: Request::Read {},
        }
    }

    #[test]
    fn a_frame_round_trips_through_a_reader_and_the_buffer() {
        let bytes = encode_frame(&sample()).unwrap();
        let back: HostFrame = read_frame(&mut &bytes[..]).unwrap().unwrap();
        assert_eq!(back, sample());
        let mut buf = FrameBuffer::new();
        for b in &bytes {
            assert!(buf.next_frame().unwrap().is_none());
            buf.push(&[*b]);
        }
        let body = buf.next_frame().unwrap().unwrap();
        assert_eq!(decode_body::<HostFrame>(&body).unwrap(), sample());
        assert_eq!(buf.pending(), 0);
    }

    #[test]
    fn the_limit_is_checked_from_the_prefix_alone() {
        let over = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
        assert!(matches!(
            read_frame_bytes(&mut &over[..]),
            Err(FrameError::TooLong { .. })
        ));
        let mut buf = FrameBuffer::new();
        buf.push(&over);
        assert!(matches!(buf.next_frame(), Err(FrameError::TooLong { .. })));
        let at = (MAX_FRAME_BYTES as u32).to_be_bytes();
        assert!(matches!(
            read_frame_bytes(&mut &at[..]),
            Err(FrameError::Truncated)
        ));
    }

    #[test]
    fn empty_truncated_and_clean_end() {
        assert!(read_frame_bytes(&mut &[][..]).unwrap().is_none());
        assert!(matches!(
            read_frame_bytes(&mut &[0, 0][..]),
            Err(FrameError::Truncated)
        ));
        assert!(matches!(
            read_frame_bytes(&mut &[0, 0, 0, 0][..]),
            Err(FrameError::Empty)
        ));
        assert!(matches!(
            read_frame_bytes(&mut &[0, 0, 0, 5, b'{'][..]),
            Err(FrameError::Truncated)
        ));
    }

    #[test]
    fn unknown_fields_and_bad_text_are_refused() {
        let extra = br#"{"type":"request","id":1,"deadline_ms":5,"body":{"verb":"read"},"x":1}"#;
        assert!(matches!(
            decode_body::<HostFrame>(extra),
            Err(FrameError::Json(_))
        ));
        let nested = br#"{"type":"request","id":1,"deadline_ms":5,"body":{"verb":"read","x":1}}"#;
        assert!(decode_body::<HostFrame>(nested).is_err());
        assert!(matches!(
            decode_body::<HostFrame>(&[0xff, 0xfe]),
            Err(FrameError::NotUtf8)
        ));
        assert!(decode_body::<HostFrame>(b"[]").is_err());
    }
}
