//! The JBD UP-series native framing, as used by Eco-Worthy rack packs.
//!
//! Framing only: this module finds and splits frames. It does not decode the
//! telemetry inside them; payloads stay raw bytes.
//!
//! Source: the open-source `lltjbd_up16s.py` driver in mr-manuel's
//! dbus-serialbattery, read at commit 99833373ffcf442e61800805393c1118db093bdf:
//! <https://github.com/mr-manuel/venus-os_dbus-serialbattery/blob/99833373ffcf442e61800805393c1118db093bdf/dbus-serialbattery/bms/lltjbd_up16s.py>
//!
//! What that source says (its `FrameHeader`, `parse_frame` and
//! `send_request_and_parse_response_internal`):
//!
//! | Bytes | Field | Notes |
//! | --- | --- | --- |
//! | 0 | address | one byte |
//! | 1 | function | `0x78` read, `0x79` write, `0x45` individual pack status |
//! | 2-3 | start address | big-endian |
//! | 4-5 | end address | big-endian; the driver sends start plus length |
//! | 6-7 | payload length in bytes | big-endian |
//! | 8.. | payload | |
//! | last 2 | CRC-16/MODBUS over everything before it | low byte first |
//!
//! Requests and responses share this layout. A read request carries no
//! payload. The driver's default line is 9600 8N1.
//!
//! **Unverified on the owner's packs.** The driver was tested by its author
//! on UP16S015 firmware 10.2.1 and 12.1.7 (per its documentation); nothing
//! here has been run against an Eco-Worthy pack. The source does not state a
//! largest frame: [`MAX_FRAME_LEN`] is this crate's own cap.

use crate::scan::be16;

/// Bytes before the payload.
pub const HEADER_LEN: usize = 8;

/// Largest JBD frame this crate accepts, header and CRC included. Not from
/// the source; chosen well above the largest read the driver makes.
pub const MAX_FRAME_LEN: usize = 1024;

/// Function code: read.
pub const FUNCTION_READ: u8 = 0x78;
/// Function code: write.
pub const FUNCTION_WRITE: u8 = 0x79;
/// Function code: individual pack status.
pub const FUNCTION_INDIVIDUAL_PACK_STATUS: u8 = 0x45;

/// Whether `code` is one of the three function codes the source uses.
pub const fn is_known_function(code: u8) -> bool {
    matches!(
        code,
        FUNCTION_READ | FUNCTION_WRITE | FUNCTION_INDIVIDUAL_PACK_STATUS
    )
}

/// Why bytes are not a JBD frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JbdError {
    /// Shorter than a header and a CRC, or shorter than the header says.
    #[error("frame is truncated")]
    Truncated,
    /// Longer than the header says.
    #[error("frame has trailing bytes")]
    TrailingBytes,
    /// Longer than [`MAX_FRAME_LEN`].
    #[error("frame is too long")]
    TooLong,
    /// A function code the source does not use.
    #[error("unknown function code {0:#04x}")]
    UnknownFunction(u8),
    /// The CRC does not match.
    #[error("bad CRC")]
    BadCrc,
}

/// One JBD frame, split into its fields. Payload bytes are left raw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JbdFrame {
    /// Pack address.
    pub address: u8,
    /// Function code.
    pub function: u8,
    /// Start address.
    pub start: u16,
    /// End address.
    pub end: u16,
    /// The payload, raw.
    pub payload: Vec<u8>,
}

impl JbdFrame {
    /// Parses and checks one whole frame.
    pub fn parse(bytes: &[u8]) -> Result<JbdFrame, JbdError> {
        if bytes.len() > MAX_FRAME_LEN {
            return Err(JbdError::TooLong);
        }
        // Header: address, function, start (2), end (2), payload length (2).
        // A frame too short for it is truncated; `get` makes that the only
        // outcome, with no panic for any input.
        let (Some(&address), Some(&function), Some(start), Some(end), Some(payload_len)) = (
            bytes.first(),
            bytes.get(1),
            be16(bytes, 2),
            be16(bytes, 4),
            be16(bytes, 6),
        ) else {
            return Err(JbdError::Truncated);
        };
        if bytes.len() < HEADER_LEN + 2 {
            return Err(JbdError::Truncated);
        }
        if !is_known_function(function) {
            return Err(JbdError::UnknownFunction(function));
        }
        let payload_len = usize::from(payload_len);
        let want = HEADER_LEN + payload_len + 2;
        if bytes.len() < want {
            return Err(JbdError::Truncated);
        }
        if bytes.len() > want {
            return Err(JbdError::TrailingBytes);
        }
        if !crate::scan::crc_ok(bytes) {
            return Err(JbdError::BadCrc);
        }
        let payload = bytes
            .get(HEADER_LEN..HEADER_LEN + payload_len)
            .ok_or(JbdError::Truncated)?
            .to_vec();
        Ok(JbdFrame {
            address,
            function,
            start,
            end,
            payload,
        })
    }

    /// Whether this looks like a read request: function `0x78` with no
    /// payload. An inference from the source's request layout; a response
    /// with an empty payload would look the same.
    pub fn looks_like_read_request(&self) -> bool {
        self.function == FUNCTION_READ && self.payload.is_empty()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::synthetic;

    #[test]
    fn parses_a_read_request_and_a_response() {
        let req = synthetic::jbd_frame(1, FUNCTION_READ, 0x1000, 0x10a0, &[]);
        let f = JbdFrame::parse(&req).unwrap();
        assert_eq!(
            (f.address, f.function, f.start, f.end, f.payload.len()),
            (1, 0x78, 0x1000, 0x10a0, 0)
        );
        assert!(f.looks_like_read_request());
        let resp = synthetic::jbd_frame(1, FUNCTION_READ, 0x1000, 0x10a0, &[0x14, 0xb4, 0, 7]);
        let f = JbdFrame::parse(&resp).unwrap();
        assert_eq!(f.payload, [0x14, 0xb4, 0, 7]);
        assert!(!f.looks_like_read_request());
        let w = synthetic::jbd_frame(2, FUNCTION_WRITE, 0x2006, 0x2008, &[0x11, 0x4a]);
        assert!(!JbdFrame::parse(&w).unwrap().looks_like_read_request());
    }

    #[test]
    fn every_failure() {
        let good = synthetic::jbd_frame(1, FUNCTION_INDIVIDUAL_PACK_STATUS, 0, 0, &[1, 2, 3]);
        assert!(JbdFrame::parse(&good).is_ok());
        assert_eq!(JbdFrame::parse(&good[..9]), Err(JbdError::Truncated));
        assert_eq!(JbdFrame::parse(&good[..12]), Err(JbdError::Truncated));
        let mut long = good.clone();
        long.push(0);
        assert_eq!(JbdFrame::parse(&long), Err(JbdError::TrailingBytes));
        let mut bad = good.clone();
        bad[9] ^= 0xff;
        assert_eq!(JbdFrame::parse(&bad), Err(JbdError::BadCrc));
        let other = synthetic::jbd_frame(1, 0x03, 0, 0, &[]);
        assert_eq!(
            JbdFrame::parse(&other),
            Err(JbdError::UnknownFunction(0x03))
        );
        assert_eq!(
            JbdFrame::parse(&vec![0u8; MAX_FRAME_LEN + 1]),
            Err(JbdError::TooLong)
        );
        let biggest = synthetic::jbd_frame(1, FUNCTION_READ, 0, 0, &vec![7; MAX_FRAME_LEN - 10]);
        assert_eq!(biggest.len(), MAX_FRAME_LEN);
        assert!(JbdFrame::parse(&biggest).is_ok());
    }

    #[test]
    fn regression_323_jbd_parse_never_panics_on_short_or_hostile_input() {
        let good = synthetic::jbd_frame(1, FUNCTION_READ, 0x1000, 0x10a0, &[1, 2, 3, 4]);
        // Every prefix is an error, never a panic, and only the whole frame
        // parses.
        for n in 0..good.len() {
            assert!(JbdFrame::parse(&good[..n]).is_err(), "{n}");
        }
        assert!(JbdFrame::parse(&good).is_ok());
        // A header that claims the largest payload with almost nothing after.
        let mut liar = vec![0u8; 12];
        liar[1] = FUNCTION_READ;
        liar[6] = 0xff;
        liar[7] = 0xff;
        assert_eq!(JbdFrame::parse(&liar), Err(JbdError::Truncated));
        // Every single-byte value in every header position.
        for pos in 0..good.len() {
            for v in 0..=255u8 {
                let mut m = good.clone();
                m[pos] = v;
                let _ = JbdFrame::parse(&m);
            }
        }
    }
}
