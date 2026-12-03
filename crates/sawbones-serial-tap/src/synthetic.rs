//! Builders for synthetic frames and captures, for tests and fixtures.
//!
//! Everything here is invented data with correct CRCs. It builds bytes in
//! memory and sends nothing: this crate has no way to transmit. The
//! committed fixtures under `tests/fixtures/` are made by
//! [`fixture_eg4_rs485`] and [`fixture_jbd_rs485`], and a test checks that
//! the files still match these functions byte for byte.

use sawbones_reading::{Ident, UtcNanos};

use crate::capture::{Capture, CaptureHeader, Chunk};
use crate::line::LineSettings;
use crate::scan::with_crc;

/// A Modbus read request (functions 0x01 to 0x04): unit, function, start
/// register, quantity, CRC.
pub fn rtu_read_request(unit: u8, function: u8, start: u16, quantity: u16) -> Vec<u8> {
    let [sh, sl] = start.to_be_bytes();
    let [qh, ql] = quantity.to_be_bytes();
    with_crc(&[unit, function, sh, sl, qh, ql])
}

/// A Modbus register read response (0x03 or 0x04): unit, function, byte
/// count, the words big-endian, CRC.
pub fn rtu_read_response(unit: u8, function: u8, words: &[u16]) -> Vec<u8> {
    let mut body = vec![unit, function, (words.len() * 2) as u8];
    for w in words {
        body.extend_from_slice(&w.to_be_bytes());
    }
    with_crc(&body)
}

/// A Modbus exception response: unit, function with the top bit set, code,
/// CRC.
pub fn rtu_exception(unit: u8, function: u8, code: u8) -> Vec<u8> {
    with_crc(&[unit, function | 0x80, code])
}

/// A Modbus write single register (0x06) frame. The request and its normal
/// response are the same bytes.
pub fn rtu_write_single(unit: u8, register: u16, value: u16) -> Vec<u8> {
    let [rh, rl] = register.to_be_bytes();
    let [vh, vl] = value.to_be_bytes();
    with_crc(&[unit, 0x06, rh, rl, vh, vl])
}

/// A JBD frame: address, function, start, end, payload length, payload, CRC.
pub fn jbd_frame(address: u8, function: u8, start: u16, end: u16, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![address, function];
    body.extend_from_slice(&start.to_be_bytes());
    body.extend_from_slice(&end.to_be_bytes());
    body.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    body.extend_from_slice(payload);
    with_crc(&body)
}

/// Fixed start time of the synthetic fixtures: 2026-11-21T12:00:00Z.
pub const FIXTURE_START_NANOS: i64 = 1_795_262_400_000_000_000;

const MS: i64 = 1_000_000;

fn header(label: &str) -> CaptureHeader {
    CaptureHeader {
        // The labels below are fixed and valid.
        label: Ident::new(label).unwrap_or_else(|_| unreachable!()),
        line_settings: LineSettings::common_9600_8n1(),
        clock_uncertainty_ns: 20 * MS as u64,
    }
}

/// Splits `bytes` into chunks of at most `max` bytes, each stamped `at`
/// plus 16 ms per earlier piece (a USB adapter's latency timer, a typical
/// default; unverified on the bench adapter).
fn chunks_of(bytes: &[u8], at: i64, max: usize, out: &mut Vec<Chunk>) {
    for (i, part) in bytes.chunks(max).enumerate() {
        out.push(Chunk {
            received_at: UtcNanos::from_unix_nanos(at + 16 * MS * i as i64),
            bytes: part.to_vec(),
        });
    }
}

/// A synthetic capture of a Modbus master polling one inverter (unit 1),
/// both directions heard, as on a two-wire RS485 line.
///
/// Every second the master reads holding registers 201 to 234 and then 100
/// to 101. Within it: one poll with no answer, one illegal-address
/// exception, one corrupted response, a response split over three chunks, a
/// request and its response in a single chunk, and line noise. Register
/// numbers follow the community map named in the repo research; the values
/// are invented.
pub fn fixture_eg4_rs485() -> Capture {
    let mut chunks = Vec::new();
    for second in 0..12i64 {
        let t = FIXTURE_START_NANOS + second * 1_000 * MS;
        let req = rtu_read_request(1, 0x03, 201, 34);
        let words: Vec<u16> = (0..34u16).map(|i| 0x0100 + i * 7 + second as u16).collect();
        let resp = rtu_read_response(1, 0x03, &words);
        match second {
            3 => {
                // No answer.
                chunks_of(&req, t, 4096, &mut chunks);
            }
            5 => {
                // The response arrives in three pieces.
                chunks_of(&req, t, 4096, &mut chunks);
                chunks_of(&resp, t + 40 * MS, 25, &mut chunks);
            }
            7 => {
                // A corrupted response: one bit flipped in the data.
                chunks_of(&req, t, 4096, &mut chunks);
                let mut bad = resp.clone();
                if let Some(b) = bad.get_mut(10) {
                    *b ^= 0x04;
                }
                chunks_of(&bad, t + 40 * MS, 4096, &mut chunks);
            }
            9 => {
                // Line noise before the request.
                chunks_of(&[0x00, 0xff, 0xf0], t - 200 * MS, 4096, &mut chunks);
                chunks_of(&req, t, 4096, &mut chunks);
                chunks_of(&resp, t + 40 * MS, 4096, &mut chunks);
            }
            _ => {
                chunks_of(&req, t, 4096, &mut chunks);
                chunks_of(&resp, t + 40 * MS, 4096, &mut chunks);
            }
        }
        // The fault registers, request and response in one chunk.
        let mut both = rtu_read_request(1, 0x03, 100, 2);
        if second == 6 {
            both.extend(rtu_exception(1, 0x03, 0x02));
        } else {
            both.extend(rtu_read_response(1, 0x03, &[0, 0]));
        }
        chunks_of(&both, t + 300 * MS, 4096, &mut chunks);
    }
    Capture {
        header: header("synthetic-eg4-rs485"),
        chunks,
    }
}

/// A synthetic capture of JBD traffic: a host reading pack status from
/// packs 1 and 2 every two seconds. Pack 2 never answers. Payload bytes are
/// invented and are not meant to decode to plausible values.
pub fn fixture_jbd_rs485() -> Capture {
    let mut chunks = Vec::new();
    for round in 0..5i64 {
        let t = FIXTURE_START_NANOS + round * 2_000 * MS;
        let req1 = jbd_frame(1, 0x78, 0x1000, 0x10a0, &[]);
        let payload: Vec<u8> = (0..64u8)
            .map(|i| i.wrapping_mul(3).wrapping_add(round as u8))
            .collect();
        let resp1 = jbd_frame(1, 0x78, 0x1000, 0x10a0, &payload);
        chunks_of(&req1, t, 4096, &mut chunks);
        chunks_of(&resp1, t + 400 * MS, 62, &mut chunks);
        let req2 = jbd_frame(2, 0x78, 0x1000, 0x10a0, &[]);
        chunks_of(&req2, t + 1_000 * MS, 4096, &mut chunks);
    }
    Capture {
        header: header("synthetic-jbd-rs485"),
        chunks,
    }
}

/// Deterministic pseudo-random bytes (a fixed linear congruential
/// generator), for "garbage" captures in tests.
pub fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .collect()
}
