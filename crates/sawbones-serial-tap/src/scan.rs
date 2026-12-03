//! Finding frames in a byte stream by length and CRC.
//!
//! At each position the scanner works out every frame length the protocols
//! allow from the bytes seen so far (for Modbus RTU, the request and the
//! response shape of the function code; for JBD, the header's payload
//! length), shortest first, and checks the CRC-16/MODBUS of each. The first
//! length whose bytes pass the shape checks and the CRC is a frame. If none
//! does, one byte is set aside as unframed and the scan slides on by one.
//!
//! The result does not depend on how the bytes were split into pushes: a
//! candidate that needs bytes not yet pushed makes the scanner wait, and
//! [`FrameScanner::finish`] settles what is left at the end.
//!
//! Sources for the Modbus shapes: Modbus Application Protocol V1.1b3,
//! section 6 (function codes, request and response layouts, quantity limits)
//! and section 7 (exception responses),
//! <https://www.modbus.org/docs/Modbus_Application_Protocol_V1_1b3.pdf>;
//! Modbus over Serial Line V1.02, section 2.5.1 (RTU frame: address,
//! function, data, CRC low byte first, 256 bytes at most),
//! <https://www.modbus.org/docs/Modbus_over_serial_line_V1_02.pdf>.
//! JBD shapes: see [`crate::jbd`].

use serde::Serialize;

use crate::jbd;

/// Longest Modbus RTU frame (serial line ADU), in bytes.
pub const RTU_MAX_FRAME_LEN: usize = 256;

/// Highest Modbus unit address; 248 to 255 are reserved.
pub const RTU_MAX_ADDRESS: u8 = 247;

/// The CRC-16/MODBUS of `bytes` (shared with the rest of the repo).
pub use sawbones_modbus_encode::crc16_modbus;

/// Whether the last two bytes of `frame` are the CRC-16/MODBUS of the rest,
/// low byte first. `false` for fewer than three bytes.
pub fn crc_ok(frame: &[u8]) -> bool {
    if frame.len() < 3 {
        return false;
    }
    let (body, crc) = frame.split_at(frame.len() - 2);
    let &[lo, hi] = crc else {
        return false;
    };
    crc16_modbus(body) == u16::from_le_bytes([lo, hi])
}

/// Appends the CRC-16/MODBUS of `body`, low byte first.
pub fn with_crc(body: &[u8]) -> Vec<u8> {
    let mut v = body.to_vec();
    v.extend_from_slice(&crc16_modbus(body).to_le_bytes());
    v
}

/// The framing a frame was found with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameProtocol {
    /// Modbus RTU.
    ModbusRtu,
    /// The JBD UP-series native framing (Eco-Worthy packs).
    JbdUp,
}

/// Which shape a frame matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameForm {
    /// A Modbus request.
    RtuRequest,
    /// A Modbus normal response.
    RtuResponse,
    /// A Modbus frame whose request and response have the same layout
    /// (0x05, 0x06, 0x08, 0x16): which one it is follows from its place in
    /// the traffic.
    RtuEcho,
    /// The bytes fit both the request and the response layout of their
    /// function code (possible for 0x01 and 0x02 at eight bytes).
    RtuAmbiguous,
    /// A Modbus exception response (function code with the top bit set).
    RtuException,
    /// A JBD frame. Requests and responses share one layout.
    Jbd,
}

/// Which framings the scanner tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Protocols {
    /// Try Modbus RTU shapes.
    pub modbus_rtu: bool,
    /// Try JBD shapes.
    pub jbd_up: bool,
}

impl Protocols {
    /// Both framings.
    pub const ALL: Protocols = Protocols {
        modbus_rtu: true,
        jbd_up: true,
    };
    /// Modbus RTU only.
    pub const MODBUS_RTU: Protocols = Protocols {
        modbus_rtu: true,
        jbd_up: false,
    };
}

impl Default for Protocols {
    fn default() -> Self {
        Self::ALL
    }
}

/// A frame the scanner found: where it is in the stream and how it matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScannedFrame {
    /// Offset of the first byte in the whole stream.
    pub offset: u64,
    /// Length in bytes, CRC included.
    pub len: usize,
    /// The framing.
    pub protocol: FrameProtocol,
    /// The shape.
    pub form: FrameForm,
}

/// One thing the scanner reports, in stream order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanEvent {
    /// A CRC-valid frame.
    Frame(ScannedFrame),
    /// A run of bytes that belong to no frame.
    Unframed {
        /// Offset of the first byte.
        offset: u64,
        /// Number of bytes.
        len: u64,
    },
}

/// A frame length a protocol allows at a position.
#[derive(Debug, Clone, Copy)]
struct Candidate {
    /// `None` when the bytes that give the length have not arrived.
    len: Option<usize>,
    protocol: FrameProtocol,
    form: FrameForm,
}

const fn rtu(len: Option<usize>, form: FrameForm) -> Candidate {
    Candidate {
        len,
        protocol: FrameProtocol::ModbusRtu,
        form,
    }
}

/// Exception codes defined by the Application Protocol, section 7.
const RTU_EXCEPTION_CODES: [u8; 9] = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x08, 0x0a, 0x0b];

/// The big-endian word at `i`, or `None` if `b` is too short. Capture bytes
/// come from a device, so nothing here indexes them directly.
pub(crate) fn be16(b: &[u8], i: usize) -> Option<u16> {
    let hi = *b.get(i)?;
    let lo = *b.get(i.checked_add(1)?)?;
    Some(u16::from_be_bytes([hi, lo]))
}

/// `5 + n` where `n` is the byte count at index 2 (a response with data).
fn len_from_count(buf: &[u8], at: usize, fixed: usize) -> Option<usize> {
    buf.get(at).map(|&n| fixed + usize::from(n))
}

fn rtu_candidates(buf: &[u8], out: &mut Vec<Candidate>) {
    use FrameForm::*;
    let (Some(&address), Some(&function)) = (buf.first(), buf.get(1)) else {
        // Not even an address and a function code yet: a wait, whatever the
        // function turns out to be.
        out.push(rtu(None, RtuRequest));
        return;
    };
    if address > RTU_MAX_ADDRESS {
        return;
    }
    match function {
        0x01..=0x04 => {
            out.push(rtu(Some(8), RtuRequest));
            out.push(rtu(len_from_count(buf, 2, 5), RtuResponse));
        }
        0x05 | 0x06 | 0x08 => out.push(rtu(Some(8), RtuEcho)),
        0x07 => {
            out.push(rtu(Some(4), RtuRequest));
            out.push(rtu(Some(5), RtuResponse));
        }
        0x0b => {
            out.push(rtu(Some(4), RtuRequest));
            out.push(rtu(Some(8), RtuResponse));
        }
        0x0f | 0x10 => {
            out.push(rtu(len_from_count(buf, 6, 9), RtuRequest));
            out.push(rtu(Some(8), RtuResponse));
        }
        0x11 => {
            out.push(rtu(Some(4), RtuRequest));
            out.push(rtu(len_from_count(buf, 2, 5), RtuResponse));
        }
        0x16 => out.push(rtu(Some(10), RtuEcho)),
        0x17 => {
            out.push(rtu(len_from_count(buf, 10, 13), RtuRequest));
            out.push(rtu(len_from_count(buf, 2, 5), RtuResponse));
        }
        0x81..=0xff => out.push(rtu(Some(5), RtuException)),
        _ => {}
    }
}

/// The shape checks beyond length and CRC, on a complete candidate. A frame
/// too short for the fields its shape needs fails the check (it cannot
/// happen for a candidate whose length came from [`rtu_candidates`], and
/// failing closed means a wrong guess about that never panics).
fn rtu_shape_ok(frame: &[u8], form: FrameForm) -> bool {
    use FrameForm::*;
    let Some(&function) = frame.get(1) else {
        return false;
    };
    let byte_at = |i: usize| frame.get(i).map(|&b| usize::from(b));
    let word_at = |i: usize| be16(frame, i);
    let check = || -> Option<bool> {
        Some(match (function, form) {
            (0x01 | 0x02, RtuRequest) => (1..=2000).contains(&word_at(4)?),
            (0x03 | 0x04, RtuRequest) => (1..=125).contains(&word_at(4)?),
            (0x01 | 0x02, RtuResponse) => (1..=250).contains(&byte_at(2)?),
            (0x03 | 0x04, RtuResponse) | (0x17, RtuResponse) => {
                let n = byte_at(2)?;
                (2..=250).contains(&n) && n % 2 == 0
            }
            (0x05, RtuEcho) => matches!(word_at(4)?, 0xff00 | 0x0000),
            (0x0f, RtuRequest) => {
                let q = word_at(4)?;
                (1..=1968).contains(&q) && byte_at(6)? == usize::from(q).div_ceil(8)
            }
            (0x10, RtuRequest) => {
                let q = word_at(4)?;
                (1..=123).contains(&q) && byte_at(6)? == 2 * usize::from(q)
            }
            (0x0f, RtuResponse) => (1..=1968).contains(&word_at(4)?),
            (0x10, RtuResponse) => (1..=123).contains(&word_at(4)?),
            (0x11, RtuResponse) => byte_at(2)? >= 1,
            (0x17, RtuRequest) => {
                let read_q = word_at(4)?;
                let write_q = word_at(8)?;
                (1..=125).contains(&read_q)
                    && (1..=121).contains(&write_q)
                    && byte_at(10)? == 2 * usize::from(write_q)
            }
            (_, RtuException) => RTU_EXCEPTION_CODES.contains(&u8::try_from(byte_at(2)?).ok()?),
            _ => true,
        })
    };
    check().unwrap_or(false)
}

fn jbd_candidates(buf: &[u8], out: &mut Vec<Candidate>) {
    let form = FrameForm::Jbd;
    let protocol = FrameProtocol::JbdUp;
    let Some(&function) = buf.get(1) else {
        out.push(Candidate {
            len: None,
            protocol,
            form,
        });
        return;
    };
    if !jbd::is_known_function(function) {
        return;
    }
    // `None` until the header's length field (bytes 6 and 7) has arrived.
    let len = be16(buf, 6).map(|n| jbd::HEADER_LEN + usize::from(n) + 2);
    out.push(Candidate {
        len,
        protocol,
        form,
    });
}

fn max_len(protocol: FrameProtocol) -> usize {
    match protocol {
        FrameProtocol::ModbusRtu => RTU_MAX_FRAME_LEN,
        FrameProtocol::JbdUp => jbd::MAX_FRAME_LEN,
    }
}

enum Decision {
    Frame(usize, FrameProtocol, FrameForm),
    Wait,
    Skip,
}

fn decide(
    buf: &[u8],
    protocols: Protocols,
    at_end: bool,
    scratch: &mut Vec<Candidate>,
) -> Decision {
    scratch.clear();
    if protocols.modbus_rtu {
        rtu_candidates(buf, scratch);
    }
    if protocols.jbd_up {
        jbd_candidates(buf, scratch);
    }
    // Lengths not yet known sort first: they could be the shortest.
    scratch.retain(|c| c.len.is_none_or(|l| l >= 4 && l <= max_len(c.protocol)));
    scratch.sort_by_key(|c| (c.len.unwrap_or(0), c.protocol));
    let mut i = 0;
    while let Some(&c) = scratch.get(i) {
        let Some(len) = c.len else {
            if at_end {
                i += 1;
                continue;
            }
            return Decision::Wait;
        };
        let Some(frame) = buf.get(..len) else {
            if at_end {
                i += 1;
                continue;
            }
            return Decision::Wait;
        };
        // Every candidate of this length, together: two RTU shapes of the
        // same length are one set of bytes, so both pass or neither does.
        let mut forms = Vec::new();
        let mut j = i;
        while let Some(&d) = scratch.get(j) {
            if d.len != Some(len) {
                break;
            }
            let shape_ok = match d.protocol {
                FrameProtocol::ModbusRtu => rtu_shape_ok(frame, d.form),
                FrameProtocol::JbdUp => true,
            };
            if shape_ok && crc_ok(frame) {
                forms.push((d.protocol, d.form));
            }
            j += 1;
        }
        if let Some(&(protocol, form)) = forms.first() {
            let rtu_forms = forms
                .iter()
                .filter(|(p, _)| *p == FrameProtocol::ModbusRtu)
                .count();
            let form = if protocol == FrameProtocol::ModbusRtu && rtu_forms > 1 {
                FrameForm::RtuAmbiguous
            } else {
                form
            };
            return Decision::Frame(len, protocol, form);
        }
        i = j;
    }
    Decision::Skip
}

/// A streaming frame finder. Push bytes as they arrive; frames and unframed
/// runs come out in order.
#[derive(Debug, Clone)]
pub struct FrameScanner {
    protocols: Protocols,
    pending: Vec<u8>,
    /// Stream offset of `pending[0]`.
    base: u64,
    /// An unframed run not yet reported: (offset, len).
    run: Option<(u64, u64)>,
    scratch: Vec<Candidate>,
}

impl FrameScanner {
    /// A scanner starting at stream offset 0.
    pub fn new(protocols: Protocols) -> Self {
        Self::starting_at(protocols, 0)
    }

    /// A scanner whose first byte is at stream offset `offset`.
    pub fn starting_at(protocols: Protocols, offset: u64) -> Self {
        Self {
            protocols,
            pending: Vec::new(),
            base: offset,
            run: None,
            scratch: Vec::new(),
        }
    }

    /// Bytes held back because a frame may still complete. At most the
    /// longest frame either protocol allows, plus the last push.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Feeds bytes in. Settled events are appended to `out`.
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<ScanEvent>) {
        self.pending.extend_from_slice(bytes);
        self.process(false, out);
    }

    /// Settles everything still held: no more bytes will come. The scanner
    /// can be used again afterwards, at the following offset.
    pub fn finish(&mut self, out: &mut Vec<ScanEvent>) {
        self.process(true, out);
        self.flush_run(out);
    }

    fn flush_run(&mut self, out: &mut Vec<ScanEvent>) {
        if let Some((offset, len)) = self.run.take() {
            out.push(ScanEvent::Unframed { offset, len });
        }
    }

    fn process(&mut self, at_end: bool, out: &mut Vec<ScanEvent>) {
        let mut pos = 0usize;
        while pos < self.pending.len() {
            let offset = self.base + pos as u64;
            let Some(rest) = self.pending.get(pos..) else {
                break;
            };
            match decide(rest, self.protocols, at_end, &mut self.scratch) {
                Decision::Wait => break,
                Decision::Frame(len, protocol, form) => {
                    self.flush_run(out);
                    out.push(ScanEvent::Frame(ScannedFrame {
                        offset,
                        len,
                        protocol,
                        form,
                    }));
                    pos += len;
                }
                Decision::Skip => {
                    match &mut self.run {
                        Some((_, len)) => *len += 1,
                        None => self.run = Some((offset, 1)),
                    }
                    pos += 1;
                }
            }
        }
        self.pending.drain(..pos.min(self.pending.len()));
        self.base += pos as u64;
    }
}

/// Scans a complete byte string in one go.
pub fn scan_all(bytes: &[u8], protocols: Protocols) -> Vec<ScanEvent> {
    let mut s = FrameScanner::new(protocols);
    let mut out = Vec::new();
    s.push(bytes, &mut out);
    s.finish(&mut out);
    out
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::synthetic;

    fn frames(events: &[ScanEvent]) -> Vec<(u64, usize, FrameForm)> {
        events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Frame(f) => Some((f.offset, f.len, f.form)),
                ScanEvent::Unframed { .. } => None,
            })
            .collect()
    }

    #[test]
    fn crc_matches_the_specification_example() {
        // Modbus over Serial Line V1.02, appendix B: 02 07 gives CRC 0x1241,
        // sent as 41 12.
        assert_eq!(crc16_modbus(&[0x02, 0x07]), 0x1241);
        assert_eq!(with_crc(&[0x02, 0x07]), [0x02, 0x07, 0x41, 0x12]);
        assert!(crc_ok(&[0x02, 0x07, 0x41, 0x12]));
        assert!(!crc_ok(&[0x02, 0x07, 0x12, 0x41]));
        assert!(!crc_ok(&[0x02, 0x07, 0x41, 0x13]));
        assert!(!crc_ok(&[0x41, 0x12]));
        assert!(!crc_ok(&[]));
    }

    #[test]
    fn finds_requests_responses_and_exceptions() {
        let req = synthetic::rtu_read_request(1, 0x03, 201, 2);
        let resp = synthetic::rtu_read_response(1, 0x03, &[0x0001, 0x0960]);
        let exc = synthetic::rtu_exception(1, 0x03, 0x02);
        let echo = synthetic::rtu_write_single(1, 300, 2);
        let mut all = Vec::new();
        for f in [&req, &resp, &exc, &echo] {
            all.extend_from_slice(f);
        }
        let ev = scan_all(&all, Protocols::MODBUS_RTU);
        assert_eq!(
            frames(&ev),
            [
                (0, 8, FrameForm::RtuRequest),
                (8, 9, FrameForm::RtuResponse),
                (17, 5, FrameForm::RtuException),
                (22, 8, FrameForm::RtuEcho),
            ]
        );
        assert_eq!(ev.len(), 4);
    }

    #[test]
    fn a_bad_crc_slides_one_byte_and_recovers() {
        let mut bad = synthetic::rtu_read_request(1, 0x03, 201, 2);
        bad[7] ^= 0x01;
        let good = synthetic::rtu_read_request(2, 0x04, 10, 4);
        let mut all = bad.clone();
        all.extend_from_slice(&good);
        let ev = scan_all(&all, Protocols::MODBUS_RTU);
        assert_eq!(ev[0], ScanEvent::Unframed { offset: 0, len: 8 });
        assert_eq!(frames(&ev), [(8, 8, FrameForm::RtuRequest)]);
        assert_eq!(ev.len(), 2);
    }

    #[test]
    fn leading_and_trailing_garbage_is_reported_as_runs() {
        let good = synthetic::rtu_read_request(1, 0x03, 0, 1);
        let mut all = vec![0xff, 0xfe, 0x00];
        all.extend_from_slice(&good);
        all.extend_from_slice(&[0x01, 0x03]);
        let ev = scan_all(&all, Protocols::MODBUS_RTU);
        assert_eq!(
            ev,
            [
                ScanEvent::Unframed { offset: 0, len: 3 },
                ScanEvent::Frame(ScannedFrame {
                    offset: 3,
                    len: 8,
                    protocol: FrameProtocol::ModbusRtu,
                    form: FrameForm::RtuRequest
                }),
                ScanEvent::Unframed { offset: 11, len: 2 },
            ]
        );
    }

    #[test]
    fn the_result_does_not_depend_on_how_bytes_were_pushed() {
        let mut all = vec![0x55];
        all.extend(synthetic::rtu_read_request(1, 0x03, 201, 34));
        let words: Vec<u16> = (0..34).collect();
        all.extend(synthetic::rtu_read_response(1, 0x03, &words));
        all.extend(synthetic::jbd_frame(1, 0x78, 0x1000, 0x10a0, &[]));
        all.extend([0x01, 0x10, 0x00]);
        all.extend(synthetic::rtu_exception(3, 0x10, 0x04));
        let whole = scan_all(&all, Protocols::ALL);
        for step in [1, 2, 3, 7, 64] {
            let mut s = FrameScanner::new(Protocols::ALL);
            let mut out = Vec::new();
            for part in all.chunks(step) {
                s.push(part, &mut out);
                assert!(s.pending_len() <= jbd::MAX_FRAME_LEN + step);
            }
            s.finish(&mut out);
            assert_eq!(out, whole, "pushed {step} at a time");
        }
        assert_eq!(frames(&whole).len(), 4);
    }

    #[test]
    fn rtu_and_jbd_frames_are_told_apart() {
        let j = synthetic::jbd_frame(1, 0x78, 0x1000, 0x10a0, &[]);
        assert_eq!(j.len(), 10);
        let ev = scan_all(&j, Protocols::ALL);
        match ev[..] {
            [ScanEvent::Frame(f)] => {
                assert_eq!(
                    (f.protocol, f.form, f.len),
                    (FrameProtocol::JbdUp, FrameForm::Jbd, 10)
                );
            }
            _ => panic!("one JBD frame expected"),
        }
        // With JBD off, the same bytes are not a frame.
        assert_eq!(
            scan_all(&j, Protocols::MODBUS_RTU),
            [ScanEvent::Unframed { offset: 0, len: 10 }]
        );
    }

    #[test]
    fn shape_checks_refuse_crc_valid_nonsense() {
        // Quantity 0 and 126 for a register read are outside the protocol.
        for q in [0u16, 126] {
            let f = synthetic::rtu_read_request(1, 0x03, 0, q);
            assert!(crc_ok(&f));
            assert_eq!(frames(&scan_all(&f, Protocols::MODBUS_RTU)), []);
        }
        // Odd byte count in a register read response.
        let f = with_crc(&[1, 0x03, 3, 0, 0, 0]);
        assert_eq!(frames(&scan_all(&f, Protocols::MODBUS_RTU)), []);
        // Reserved address.
        let f = with_crc(&[248, 0x03, 0, 0, 0, 1]);
        assert_eq!(frames(&scan_all(&f, Protocols::MODBUS_RTU)), []);
        // Exception code not defined by the protocol.
        let f = with_crc(&[1, 0x83, 0x07]);
        assert_eq!(frames(&scan_all(&f, Protocols::MODBUS_RTU)), []);
        // Write single coil with a value other than ON or OFF.
        let f = with_crc(&[1, 0x05, 0, 1, 0x12, 0x34]);
        assert_eq!(frames(&scan_all(&f, Protocols::MODBUS_RTU)), []);
        // Write multiple registers whose byte count is not twice the quantity.
        let f = with_crc(&[1, 0x10, 0, 1, 0, 1, 3, 0, 0, 0]);
        assert_eq!(frames(&scan_all(&f, Protocols::MODBUS_RTU)), []);
        // A function code nobody defines here.
        let f = with_crc(&[1, 0x41, 0, 0, 0, 0]);
        assert_eq!(frames(&scan_all(&f, Protocols::MODBUS_RTU)), []);
    }

    #[test]
    fn eight_byte_coil_read_is_marked_ambiguous() {
        // 01 01 03 xx xx xx: a response with three data bytes, and also a
        // request for coils from 0x03xx.
        let f = with_crc(&[1, 0x01, 0x03, 0x00, 0x00, 0x10]);
        assert_eq!(
            frames(&scan_all(&f, Protocols::MODBUS_RTU)),
            [(0, 8, FrameForm::RtuAmbiguous)]
        );
    }

    #[test]
    fn other_function_shapes() {
        let cases: Vec<(Vec<u8>, FrameForm)> = vec![
            (with_crc(&[1, 0x07]), FrameForm::RtuRequest),
            (with_crc(&[1, 0x07, 0x6d]), FrameForm::RtuResponse),
            (with_crc(&[1, 0x0b, 0, 0, 0, 3]), FrameForm::RtuResponse),
            (
                with_crc(&[1, 0x0f, 0, 0x13, 0, 10, 2, 0xcd, 0x01]),
                FrameForm::RtuRequest,
            ),
            (with_crc(&[1, 0x0f, 0, 0x13, 0, 10]), FrameForm::RtuResponse),
            (with_crc(&[1, 0x10, 0, 1, 0, 2]), FrameForm::RtuResponse),
            (with_crc(&[1, 0x11]), FrameForm::RtuRequest),
            (with_crc(&[1, 0x11, 2, 0x42, 0xff]), FrameForm::RtuResponse),
            (
                with_crc(&[1, 0x16, 0, 4, 0, 0xf2, 0, 0x25]),
                FrameForm::RtuEcho,
            ),
            (
                with_crc(&[
                    1, 0x17, 0, 3, 0, 6, 0, 14, 0, 3, 6, 0, 0xff, 0, 0xff, 0, 0xff,
                ]),
                FrameForm::RtuRequest,
            ),
            (with_crc(&[1, 0x17, 4, 0, 1, 0, 2]), FrameForm::RtuResponse),
            (with_crc(&[1, 0x08, 0, 0, 0xa5, 0x37]), FrameForm::RtuEcho),
            (with_crc(&[1, 0x05, 0, 0xac, 0xff, 0]), FrameForm::RtuEcho),
            (with_crc(&[0, 0x06, 0, 1, 0, 3]), FrameForm::RtuEcho),
        ];
        for (f, form) in cases {
            assert_eq!(
                frames(&scan_all(&f, Protocols::MODBUS_RTU)),
                [(0, f.len(), form)],
                "{f:02x?}"
            );
        }
    }

    #[test]
    fn an_over_long_jbd_length_is_not_waited_for() {
        // Payload length 0xffff: longer than any JBD frame, so not a candidate.
        let b = [1, 0x78, 0x10, 0x00, 0x10, 0xa0, 0xff, 0xff];
        let jbd_only = Protocols {
            modbus_rtu: false,
            jbd_up: true,
        };
        let mut s = FrameScanner::new(jbd_only);
        let mut out = Vec::new();
        s.push(&b, &mut out);
        // Only the last byte is held: it could start a header.
        assert_eq!(s.pending_len(), 1);
        s.finish(&mut out);
        assert_eq!(out, [ScanEvent::Unframed { offset: 0, len: 8 }]);
    }

    #[test]
    fn the_scanner_waits_for_an_incomplete_frame_then_settles_at_finish() {
        let f = synthetic::rtu_read_request(1, 0x03, 201, 2);
        let mut s = FrameScanner::starting_at(Protocols::MODBUS_RTU, 100);
        let mut out = Vec::new();
        s.push(&f[..5], &mut out);
        assert!(out.is_empty());
        assert_eq!(s.pending_len(), 5);
        s.finish(&mut out);
        assert_eq!(
            out,
            [ScanEvent::Unframed {
                offset: 100,
                len: 5
            }]
        );
        out.clear();
        s.push(&f, &mut out);
        assert_eq!(frames(&out), [(105, 8, FrameForm::RtuRequest)]);
    }

    #[test]
    fn regression_323_shape_check_fails_closed_on_a_short_frame() {
        use FrameForm::*;
        for form in [
            RtuRequest,
            RtuResponse,
            RtuEcho,
            RtuAmbiguous,
            RtuException,
            Jbd,
        ] {
            for function in 0..=255u8 {
                for len in 0..13usize {
                    let mut bytes = vec![0x11; len];
                    if let Some(b) = bytes.get_mut(1) {
                        *b = function;
                    }
                    let _ = rtu_shape_ok(&bytes, form);
                }
            }
        }
        assert!(!rtu_shape_ok(&[], RtuRequest));
        assert!(!rtu_shape_ok(&[1, 0x0f, 0, 0, 0, 1], RtuRequest));
        assert!(!rtu_shape_ok(&[1, 0x83], RtuException));
    }

    #[test]
    fn regression_323_the_scanner_survives_pseudo_random_bytes_in_any_split() {
        // A fixed linear congruential stream: deterministic, no clock.
        let mut x: u32 = 0x1234_5678;
        let mut bytes = Vec::new();
        for _ in 0..4096 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            // Bias toward plausible addresses and function codes.
            bytes.push(match (x >> 24) % 4 {
                0 => 0x01,
                1 => 0x03,
                2 => 0x78,
                _ => (x >> 16) as u8,
            });
        }
        let whole = scan_all(&bytes, Protocols::ALL);
        for split in [1usize, 2, 3, 7, 64, 255] {
            let mut s = FrameScanner::new(Protocols::ALL);
            let mut out = Vec::new();
            for piece in bytes.chunks(split) {
                s.push(piece, &mut out);
            }
            s.finish(&mut out);
            let frames = |e: &[ScanEvent]| {
                e.iter()
                    .filter(|e| matches!(e, ScanEvent::Frame(_)))
                    .count()
            };
            assert_eq!(frames(&out), frames(&whole), "split {split}");
        }
    }
}
