//! Modbus RTU classification and request/response pairing.
//!
//! Register values are left as raw 16-bit words. What a register means is
//! another crate's job (`sawbones-regmap`), and nothing here is verified
//! against the owner's inverter.
//!
//! # One direction or two
//!
//! On a two-wire RS485 line every device shares one pair, so a listener
//! hears requests and responses. An RS232 link has a separate wire for each
//! direction, and a tap whose single receive line is wired to one of them
//! hears only that side: only the inverter's responses, or only Solar
//! Assistant's requests. Pairing still works on such a capture; it reports
//! every frame as [`ExchangeOutcome::ResponseWithoutRequest`] or
//! [`ExchangeOutcome::NoResponse`], which is itself the sign of a one-sided
//! tap.

use serde::Serialize;

use crate::scan::{be16, FrameForm, FrameProtocol};
use crate::segment::Frame;

/// What role a Modbus frame plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RtuKind {
    /// A request from the master.
    Request,
    /// A normal response.
    Response,
    /// An exception response.
    Exception,
    /// Request and response share a layout and these bytes fit either; the
    /// role follows from the traffic around it.
    RequestOrResponse,
}

/// A classified Modbus RTU frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RtuFrame {
    /// Unit address (0 is a broadcast).
    pub address: u8,
    /// Function code, without the exception bit.
    pub function: u8,
    /// The frame's role.
    pub kind: RtuKind,
    /// Whether the CRC checked. Always `true` for frames the scanner found.
    pub crc_ok: bool,
    /// First register or coil, where the layout carries one.
    pub start: Option<u16>,
    /// Quantity of registers or coils, where the layout carries one.
    pub quantity: Option<u16>,
    /// Byte count field, where the layout carries one.
    pub byte_count: Option<u8>,
    /// Register words carried, raw, big-endian on the wire.
    pub words: Vec<u16>,
    /// Exception code, for an exception response.
    pub exception_code: Option<u8>,
}

fn words(b: &[u8]) -> Vec<u16> {
    b.chunks_exact(2)
        .filter_map(|p| match *p {
            [hi, lo] => Some(u16::from_be_bytes([hi, lo])),
            _ => None,
        })
        .collect()
}

/// Classifies a frame. `None` for a frame that is not Modbus RTU, and for
/// one too short for the fields its form needs (a frame from the scanner is
/// never short; a hand-built [`Frame`] might be, and the answer is `None`,
/// not a panic).
pub fn classify(frame: &Frame) -> Option<RtuFrame> {
    if frame.protocol != FrameProtocol::ModbusRtu {
        return None;
    }
    let b = &frame.bytes;
    let body = b.get(..b.len().checked_sub(2)?)?;
    let mut f = RtuFrame {
        address: *b.first()?,
        function: *b.get(1)? & 0x7f,
        kind: RtuKind::Request,
        crc_ok: crate::scan::crc_ok(b),
        start: None,
        quantity: None,
        byte_count: None,
        words: Vec::new(),
        exception_code: None,
    };
    let address_quantity = |f: &mut RtuFrame| -> Option<()> {
        f.start = Some(be16(b, 2)?);
        f.quantity = Some(be16(b, 4)?);
        Some(())
    };
    // The words after byte `from`, up to the CRC.
    let words_from = |from: usize| -> Option<Vec<u16>> { Some(words(body.get(from..)?)) };
    match frame.form {
        FrameForm::RtuException => {
            f.kind = RtuKind::Exception;
            f.exception_code = Some(*b.get(2)?);
        }
        FrameForm::RtuRequest => {
            f.kind = RtuKind::Request;
            match f.function {
                0x01..=0x04 => address_quantity(&mut f)?,
                0x0f | 0x10 => {
                    address_quantity(&mut f)?;
                    f.byte_count = Some(*b.get(6)?);
                    if f.function == 0x10 {
                        f.words = words_from(7)?;
                    }
                }
                0x17 => {
                    address_quantity(&mut f)?;
                    f.byte_count = Some(*b.get(10)?);
                    f.words = words_from(11)?;
                }
                _ => {}
            }
        }
        FrameForm::RtuResponse => {
            f.kind = RtuKind::Response;
            match f.function {
                0x01..=0x04 | 0x11 | 0x17 => {
                    f.byte_count = Some(*b.get(2)?);
                    if matches!(f.function, 0x03 | 0x04 | 0x17) {
                        f.words = words_from(3)?;
                    }
                }
                0x0f | 0x10 => address_quantity(&mut f)?,
                _ => {}
            }
        }
        FrameForm::RtuEcho | FrameForm::RtuAmbiguous => {
            f.kind = RtuKind::RequestOrResponse;
            match f.function {
                0x05 | 0x06 => {
                    f.start = Some(be16(b, 2)?);
                    if f.function == 0x06 {
                        f.words = vec![be16(b, 4)?];
                    }
                }
                0x01 | 0x02 => {
                    // Fits a request and a response: keep both readings'
                    // fields open rather than guess.
                    address_quantity(&mut f)?;
                    f.byte_count = Some(*b.get(2)?);
                }
                _ => {}
            }
        }
        FrameForm::Jbd => return None,
    }
    Some(f)
}

/// How a request fared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "code")]
pub enum ExchangeOutcome {
    /// A matching normal response followed.
    Answered,
    /// A matching exception response followed, with this code.
    Exception(u8),
    /// The next frame was another request, a response from another unit, or
    /// the capture ended.
    NoResponse,
    /// A response with no request before it (not heard, or a one-sided tap).
    ResponseWithoutRequest,
    /// A request to address 0. Broadcasts get no response.
    Broadcast,
}

/// One request and what followed, or a response on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Exchange {
    /// Unit address.
    pub address: u8,
    /// Function code, without the exception bit.
    pub function: u8,
    /// Index of the request in the frame list, if one was heard.
    pub request: Option<usize>,
    /// Index of the response in the frame list, if one was heard.
    pub response: Option<usize>,
    /// What happened.
    pub outcome: ExchangeOutcome,
    /// Response completion minus request completion, host times, if both
    /// were heard. As coarse as the chunk times (see [`crate::segment`]).
    pub latency_ns: Option<i64>,
    /// For a read answered normally: whether the response's byte count fits
    /// the requested quantity. `None` where the function has no such rule.
    pub size_consistent: Option<bool>,
}

fn size_consistent(req: &RtuFrame, resp: &RtuFrame) -> Option<bool> {
    let (q, n) = (usize::from(req.quantity?), usize::from(resp.byte_count?));
    match req.function {
        0x03 | 0x04 => Some(n == 2 * q),
        0x01 | 0x02 => Some(n == q.div_ceil(8)),
        _ => None,
    }
}

/// Pairs requests with responses, in order. Frames that are not Modbus RTU
/// are skipped. Indices in the result point into `frames`.
///
/// Modbus RTU has one master and one outstanding request at a time, so a
/// request is answered by the next frame or not at all.
pub fn pair(frames: &[Frame]) -> Vec<Exchange> {
    let mut out = Vec::new();
    let mut pending: Option<(usize, RtuFrame)> = None;
    let close = |out: &mut Vec<Exchange>, (i, r): (usize, RtuFrame)| {
        out.push(Exchange {
            address: r.address,
            function: r.function,
            request: Some(i),
            response: None,
            outcome: ExchangeOutcome::NoResponse,
            latency_ns: None,
            size_consistent: None,
        });
    };
    for (i, frame) in frames.iter().enumerate() {
        let Some(c) = classify(frame) else { continue };
        let matches_pending = pending.as_ref().is_some_and(|(pi, p)| {
            p.address == c.address
                && p.function == c.function
                && (c.kind != RtuKind::RequestOrResponse
                    || frame.form == FrameForm::RtuAmbiguous
                    || frames.get(*pi).is_some_and(|f| f.bytes == frame.bytes))
        });
        let is_response = match c.kind {
            RtuKind::Response | RtuKind::Exception => true,
            RtuKind::Request => false,
            RtuKind::RequestOrResponse => matches_pending,
        };
        if !is_response {
            if let Some(p) = pending.take() {
                close(&mut out, p);
            }
            if c.address == 0 {
                out.push(Exchange {
                    address: 0,
                    function: c.function,
                    request: Some(i),
                    response: None,
                    outcome: ExchangeOutcome::Broadcast,
                    latency_ns: None,
                    size_consistent: None,
                });
            } else {
                pending = Some((i, c));
            }
            continue;
        }
        if matches_pending {
            if let Some((pi, p)) = pending.take() {
                let outcome = match c.exception_code {
                    Some(code) => ExchangeOutcome::Exception(code),
                    None => ExchangeOutcome::Answered,
                };
                out.push(Exchange {
                    address: c.address,
                    function: c.function,
                    request: Some(pi),
                    response: Some(i),
                    outcome,
                    latency_ns: frames
                        .get(pi)
                        .map(|req| frame.last_at.nanos_since(req.last_at)),
                    size_consistent: match outcome {
                        ExchangeOutcome::Answered => size_consistent(&p, &c),
                        _ => None,
                    },
                });
            }
            continue;
        }
        if let Some(p) = pending.take() {
            close(&mut out, p);
        }
        out.push(Exchange {
            address: c.address,
            function: c.function,
            request: None,
            response: Some(i),
            outcome: ExchangeOutcome::ResponseWithoutRequest,
            latency_ns: None,
            size_consistent: None,
        });
    }
    if let Some(p) = pending.take() {
        close(&mut out, p);
    }
    out
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::scan::{scan_all, Protocols, ScanEvent};
    use crate::synthetic;
    use sawbones_reading::UtcNanos;

    /// Frames from byte strings, one per millisecond.
    fn frames(parts: &[Vec<u8>]) -> Vec<Frame> {
        let mut out = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            let ev = scan_all(p, Protocols::ALL);
            let [ScanEvent::Frame(f)] = ev[..] else {
                panic!("part {i} is not exactly one frame");
            };
            let at = UtcNanos::from_unix_nanos(i as i64 * 1_000_000);
            out.push(Frame {
                offset: 0,
                first_at: at,
                last_at: at,
                protocol: f.protocol,
                form: f.form,
                bytes: p.clone(),
            });
        }
        out
    }

    #[test]
    fn classifies_reads_and_keeps_words_raw() {
        let f = frames(&[
            synthetic::rtu_read_request(1, 0x03, 201, 2),
            synthetic::rtu_read_response(1, 0x03, &[0x0001, 0x0960]),
            synthetic::rtu_exception(1, 0x04, 0x02),
        ]);
        let req = classify(&f[0]).unwrap();
        assert_eq!(
            (
                req.address,
                req.function,
                req.kind,
                req.start,
                req.quantity,
                req.crc_ok
            ),
            (1, 0x03, RtuKind::Request, Some(201), Some(2), true)
        );
        let resp = classify(&f[1]).unwrap();
        assert_eq!(resp.kind, RtuKind::Response);
        assert_eq!(resp.byte_count, Some(4));
        assert_eq!(resp.words, [0x0001, 0x0960]);
        let exc = classify(&f[2]).unwrap();
        assert_eq!(
            (exc.function, exc.kind, exc.exception_code),
            (0x04, RtuKind::Exception, Some(0x02))
        );
    }

    #[test]
    fn classifies_writes() {
        let w10 = crate::scan::with_crc(&[1, 0x10, 0x01, 0x2c, 0, 2, 4, 0, 1, 0, 2]);
        let f = frames(&[w10, synthetic::rtu_write_single(1, 300, 2)]);
        let c = classify(&f[0]).unwrap();
        assert_eq!(
            (c.kind, c.start, c.quantity, c.byte_count, c.words.clone()),
            (RtuKind::Request, Some(300), Some(2), Some(4), vec![1, 2])
        );
        let c = classify(&f[1]).unwrap();
        assert_eq!(
            (c.kind, c.start, c.words.clone()),
            (RtuKind::RequestOrResponse, Some(300), vec![2])
        );
    }

    #[test]
    fn a_jbd_frame_is_not_classified() {
        let f = frames(&[synthetic::jbd_frame(1, 0x78, 0x1000, 0x10a0, &[])]);
        assert_eq!(classify(&f[0]), None);
        assert!(pair(&f).is_empty());
    }

    #[test]
    fn pairs_answers_exceptions_missing_responses_and_strays() {
        let f = frames(&[
            synthetic::rtu_read_request(1, 0x03, 201, 2),
            synthetic::rtu_read_response(1, 0x03, &[1, 2]),
            // No answer to this one: the next frame is another request.
            synthetic::rtu_read_request(1, 0x03, 100, 2),
            synthetic::rtu_read_request(1, 0x04, 5, 1),
            synthetic::rtu_exception(1, 0x04, 0x02),
            // A response nobody asked for.
            synthetic::rtu_read_response(2, 0x03, &[7]),
            // The wrong unit answers.
            synthetic::rtu_read_request(3, 0x03, 0, 1),
            synthetic::rtu_read_response(4, 0x03, &[7]),
            // Wrong size.
            synthetic::rtu_read_request(1, 0x03, 0, 3),
            synthetic::rtu_read_response(1, 0x03, &[7]),
            // Write single: the echo is the answer.
            synthetic::rtu_write_single(1, 300, 2),
            synthetic::rtu_write_single(1, 300, 2),
            // Broadcast, then a request the capture cuts off.
            crate::scan::with_crc(&[0, 0x06, 0, 1, 0, 1]),
            synthetic::rtu_read_request(5, 0x03, 0, 1),
        ]);
        let got: Vec<_> = pair(&f)
            .iter()
            .map(|e| (e.request, e.response, e.outcome, e.size_consistent))
            .collect();
        use ExchangeOutcome::*;
        assert_eq!(
            got,
            [
                (Some(0), Some(1), Answered, Some(true)),
                (Some(2), None, NoResponse, None),
                (Some(3), Some(4), Exception(2), None),
                (None, Some(5), ResponseWithoutRequest, None),
                (Some(6), None, NoResponse, None),
                (None, Some(7), ResponseWithoutRequest, None),
                (Some(8), Some(9), Answered, Some(false)),
                (Some(10), Some(11), Answered, None),
                (Some(12), None, Broadcast, None),
                (Some(13), None, NoResponse, None),
            ]
        );
        let first = pair(&f)[0];
        assert_eq!(first.latency_ns, Some(1_000_000));
        assert_eq!((first.address, first.function), (1, 0x03));
    }

    #[test]
    fn two_different_echo_frames_are_two_requests() {
        let f = frames(&[
            synthetic::rtu_write_single(1, 300, 2),
            synthetic::rtu_write_single(1, 301, 2),
        ]);
        let got: Vec<_> = pair(&f).iter().map(|e| e.outcome).collect();
        assert_eq!(
            got,
            [ExchangeOutcome::NoResponse, ExchangeOutcome::NoResponse]
        );
    }

    #[test]
    fn coil_read_sizes_and_ambiguous_frames() {
        // 19 coils need 3 bytes; the 8-byte response is ambiguous by shape.
        let req = synthetic::rtu_read_request(1, 0x01, 0x13, 19);
        let resp = crate::scan::with_crc(&[1, 0x01, 3, 0x00, 0x00, 0x05]);
        let f = frames(&[req, resp]);
        assert_eq!(f[1].form, FrameForm::RtuAmbiguous);
        let e = pair(&f);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].outcome, ExchangeOutcome::Answered);
        assert_eq!(e[0].size_consistent, Some(true));
    }

    #[test]
    fn a_one_sided_capture_shows_as_strays() {
        let f = frames(&[
            synthetic::rtu_read_response(1, 0x03, &[1]),
            synthetic::rtu_read_response(1, 0x03, &[2]),
        ]);
        assert!(pair(&f)
            .iter()
            .all(|e| e.outcome == ExchangeOutcome::ResponseWithoutRequest));
    }

    #[test]
    fn outcomes_serialise_with_a_kind_tag() {
        assert_eq!(
            serde_json::to_string(&ExchangeOutcome::Exception(2)).unwrap(),
            r#"{"kind":"exception","code":2}"#
        );
        assert_eq!(
            serde_json::to_string(&ExchangeOutcome::NoResponse).unwrap(),
            r#"{"kind":"no_response"}"#
        );
    }

    #[test]
    fn regression_323_classify_never_panics_on_a_short_hand_built_frame() {
        let at = UtcNanos::from_unix_nanos(0);
        let forms = [
            FrameForm::RtuRequest,
            FrameForm::RtuResponse,
            FrameForm::RtuEcho,
            FrameForm::RtuAmbiguous,
            FrameForm::RtuException,
            FrameForm::Jbd,
        ];
        for form in forms {
            for function in 0..=255u8 {
                for len in 0..24usize {
                    let mut bytes = vec![0x5a; len];
                    if let Some(b) = bytes.get_mut(1) {
                        *b = function;
                    }
                    let frame = Frame {
                        offset: 0,
                        first_at: at,
                        last_at: at,
                        protocol: FrameProtocol::ModbusRtu,
                        form,
                        bytes,
                    };
                    let _ = classify(&frame);
                    let _ = pair(std::slice::from_ref(&frame));
                }
            }
        }
        // Concrete cases: too short for the fields the form needs is `None`.
        let short = |form, bytes: &[u8]| Frame {
            offset: 0,
            first_at: at,
            last_at: at,
            protocol: FrameProtocol::ModbusRtu,
            form,
            bytes: bytes.to_vec(),
        };
        assert!(classify(&short(FrameForm::RtuRequest, &[])).is_none());
        assert!(classify(&short(FrameForm::RtuRequest, &[1, 3, 0])).is_none());
        assert!(classify(&short(FrameForm::RtuRequest, &[1, 3, 0, 0, 0])).is_none());
        assert!(classify(&short(FrameForm::RtuRequest, &[1, 0x10, 0, 0, 0, 1, 2, 9])).is_none());
        assert!(classify(&short(FrameForm::RtuException, &[1, 0x83])).is_none());
        // A whole one still classifies.
        let ok = classify(&short(
            FrameForm::RtuRequest,
            &crate::scan::with_crc(&[1, 3, 0, 0, 0, 1]),
        ))
        .unwrap();
        assert_eq!((ok.start, ok.quantity), (Some(0), Some(1)));
    }
}
