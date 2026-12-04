//! The byte format of the reading store: frames, record bodies, the CRC.
//!
//! One frame is
//!
//! | Bytes | Meaning |
//! | --- | --- |
//! | 2 | `len`, little endian, the length of the body: 1 to [`MAX_BODY`] |
//! | 4 | CRC-32 (IEEE) of the two `len` bytes followed by the body, little endian |
//! | `len` | the body: one kind byte, then the record's fields, all little endian |
//!
//! A reader that meets a frame it cannot accept (too short, `len` zero or too
//! large, CRC wrong, or a body that does not decode into valid types) stops
//! there. It never guesses where the next frame starts, so a damaged frame is
//! never read as a different, valid one.

use sawbones_reading::{DecimalValue, Ident, Trust, Unit, UtcNanos};

use super::{Freshness, SeriesKey, TimeQuality};

/// Bytes of a frame outside its body.
pub(crate) const FRAME_OVERHEAD: usize = 6;
/// The longest body. The longest real body is a series definition with every
/// name full: 417 bytes.
pub(crate) const MAX_BODY: usize = 512;
/// The longest frame.
pub(crate) const MAX_FRAME: usize = FRAME_OVERHEAD + MAX_BODY;

/// The label at the start of every segment's header record.
pub(crate) const MAGIC: &[u8; 6] = b"SAWRS1";
/// The format version this code writes and reads.
pub(crate) const FORMAT_VERSION: u8 = 1;

const KIND_HEADER: u8 = 1;
const KIND_SERIES: u8 = 2;
const KIND_DATA: u8 = 3;

/// The series index of a data record body, read without checking anything
/// else (a reader that skips frames of other series only needs this).
pub(crate) fn raw_data_sidx(body: &[u8]) -> Option<u32> {
    if body.first() != Some(&KIND_DATA) {
        return None;
    }
    body.get(1..5)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
}

/// The length of the frame at the start of `bytes` from its length field
/// alone, with the body, when the length is plausible and the frame fits.
/// The CRC is not checked.
pub(crate) fn frame_unverified(bytes: &[u8]) -> Option<(&[u8], usize)> {
    let head = bytes.get(..FRAME_OVERHEAD)?;
    let len = usize::from(u16::from_le_bytes([head[0], head[1]]));
    if len == 0 || len > MAX_BODY {
        return None;
    }
    let body = bytes.get(FRAME_OVERHEAD..FRAME_OVERHEAD + len)?;
    Some((body, FRAME_OVERHEAD + len))
}

/// CRC-32 (IEEE 802.3, reflected), the same as zlib's `crc32`.
pub(crate) fn crc32(parts: &[&[u8]]) -> u32 {
    const fn table() -> [u32; 256] {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    }
    static TABLE: [u32; 256] = table();
    let mut c = 0xFFFF_FFFFu32;
    for part in parts {
        for &b in *part {
            c = TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    !c
}

/// Wraps `body` in a frame and appends it to `out`.
pub(crate) fn push_frame(out: &mut Vec<u8>, body: &[u8]) {
    debug_assert!(!body.is_empty() && body.len() <= MAX_BODY);
    let len = u16::try_from(body.len()).unwrap_or(u16::MAX).to_le_bytes();
    out.extend_from_slice(&len);
    out.extend_from_slice(&crc32(&[&len, body]).to_le_bytes());
    out.extend_from_slice(body);
}

/// Why a frame could not be taken from the bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameStop {
    /// Fewer bytes are left than the frame needs: the usual shape of a write
    /// cut short.
    Incomplete,
    /// The length is zero (a zero-filled tail) or above [`MAX_BODY`].
    BadLength,
    /// The CRC does not match.
    BadCrc,
}

/// Takes the frame at the start of `bytes`: its body and the bytes it used.
pub(crate) fn take_frame(bytes: &[u8]) -> Result<(&[u8], usize), FrameStop> {
    let Some(head) = bytes.get(..FRAME_OVERHEAD) else {
        return Err(FrameStop::Incomplete);
    };
    let len_bytes = [head[0], head[1]];
    let len = usize::from(u16::from_le_bytes(len_bytes));
    if len == 0 || len > MAX_BODY {
        return Err(FrameStop::BadLength);
    }
    let Some(body) = bytes.get(FRAME_OVERHEAD..FRAME_OVERHEAD + len) else {
        return Err(FrameStop::Incomplete);
    };
    let want = u32::from_le_bytes([head[2], head[3], head[4], head[5]]);
    if crc32(&[&len_bytes, body]) != want {
        return Err(FrameStop::BadCrc);
    }
    Ok((body, FRAME_OVERHEAD + len))
}

/// A segment's first record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    pub store_id: u64,
    pub first_gseq: u64,
    pub created_ns: i64,
}

/// The definition of a series in one segment: a local index and the key. The
/// version counter is carried so a series keeps counting after every older
/// segment has rolled away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SeriesDef {
    pub sidx: u32,
    pub next_seq: u64,
    pub key: SeriesKey,
}

/// One stored reading, as it is in a segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DataRec {
    pub sidx: u32,
    pub seq: u64,
    pub recorded_at: UtcNanos,
    pub received_at: UtcNanos,
    pub identity: u64,
    pub trust: Trust,
    pub freshness: Freshness,
    pub time_quality: TimeQuality,
    pub value: DecimalValue,
}

/// A decoded record body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Record {
    Header(Header),
    Series(SeriesDef),
    Data(DataRec),
}

pub(crate) const fn trust_code(t: Trust) -> u8 {
    match t {
        Trust::Unverified => 0,
        Trust::AgentInferred => 1,
        Trust::Documented => 2,
        Trust::OperatorAttested => 3,
        Trust::Measured => 4,
    }
}

const fn trust_from(code: u8) -> Option<Trust> {
    Some(match code {
        0 => Trust::Unverified,
        1 => Trust::AgentInferred,
        2 => Trust::Documented,
        3 => Trust::OperatorAttested,
        4 => Trust::Measured,
        _ => return None,
    })
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.push(u8::try_from(s.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(s.as_bytes());
}

pub(crate) fn encode_header(h: &Header) -> Vec<u8> {
    let mut b = vec![KIND_HEADER];
    b.extend_from_slice(MAGIC);
    b.push(FORMAT_VERSION);
    b.extend_from_slice(&h.store_id.to_le_bytes());
    b.extend_from_slice(&h.first_gseq.to_le_bytes());
    b.extend_from_slice(&h.created_ns.to_le_bytes());
    b
}

pub(crate) fn encode_series(d: &SeriesDef) -> Vec<u8> {
    let mut b = vec![KIND_SERIES];
    b.extend_from_slice(&d.sidx.to_le_bytes());
    b.extend_from_slice(&d.next_seq.to_le_bytes());
    put_str(&mut b, d.key.instrument.as_str());
    put_str(&mut b, d.key.source.as_str());
    put_str(&mut b, d.key.quantity.as_str());
    put_str(&mut b, d.key.unit.as_ref().map_or("", Unit::as_str));
    b
}

pub(crate) fn encode_data(d: &DataRec) -> Vec<u8> {
    let mut b = vec![KIND_DATA];
    b.extend_from_slice(&d.sidx.to_le_bytes());
    b.extend_from_slice(&d.seq.to_le_bytes());
    b.extend_from_slice(&d.recorded_at.as_unix_nanos().to_le_bytes());
    b.extend_from_slice(&d.received_at.as_unix_nanos().to_le_bytes());
    b.extend_from_slice(&d.identity.to_le_bytes());
    b.push(trust_code(d.trust));
    b.push(d.freshness.code());
    b.push(d.time_quality.code());
    put_str(&mut b, d.value.text());
    b
}

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.take(8)
            .and_then(|b| b.try_into().ok())
            .map(i64::from_le_bytes)
    }
    fn str(&mut self) -> Option<&'a str> {
        let n = usize::from(self.u8()?);
        std::str::from_utf8(self.take(n)?).ok()
    }
    fn done(&self) -> bool {
        self.0.is_empty()
    }
}

/// Decodes a record body. `None` when it is not a record of this version,
/// has trailing bytes, or holds a value that does not pass the same checks as
/// when it was made.
pub(crate) fn decode(body: &[u8]) -> Option<Record> {
    let mut c = Cur(body);
    let rec = match c.u8()? {
        KIND_HEADER => {
            if c.take(MAGIC.len())? != MAGIC || c.u8()? != FORMAT_VERSION {
                return None;
            }
            Record::Header(Header {
                store_id: c.u64()?,
                first_gseq: c.u64()?,
                created_ns: c.i64()?,
            })
        }
        KIND_SERIES => {
            let sidx = c.u32()?;
            let next_seq = c.u64()?;
            let instrument = Ident::new(c.str()?).ok()?;
            let source = Ident::new(c.str()?).ok()?;
            let quantity = Ident::new(c.str()?).ok()?;
            let unit = match c.str()? {
                "" => None,
                u => Some(Unit::new(u).ok()?),
            };
            Record::Series(SeriesDef {
                sidx,
                next_seq,
                key: SeriesKey {
                    instrument,
                    source,
                    quantity,
                    unit,
                },
            })
        }
        KIND_DATA => Record::Data(DataRec {
            sidx: c.u32()?,
            seq: c.u64()?,
            recorded_at: UtcNanos::from_unix_nanos(c.i64()?),
            received_at: UtcNanos::from_unix_nanos(c.i64()?),
            identity: c.u64()?,
            trust: trust_from(c.u8()?)?,
            freshness: Freshness::from_code(c.u8()?)?,
            time_quality: TimeQuality::from_code(c.u8()?)?,
            value: DecimalValue::parse(c.str()?).ok()?,
        }),
        _ => return None,
    };
    c.done().then_some(rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SeriesKey {
        SeriesKey {
            instrument: Ident::new("dmm1").unwrap(),
            source: Ident::new("dmm1/main").unwrap(),
            quantity: Ident::new("volt_dc").unwrap(),
            unit: Some(Unit::new("V").unwrap()),
        }
    }

    fn data() -> DataRec {
        DataRec {
            sidx: 3,
            seq: 9,
            recorded_at: UtcNanos::from_unix_nanos(1_000),
            received_at: UtcNanos::from_unix_nanos(990),
            identity: 0xDEAD_BEEF,
            trust: Trust::Measured,
            freshness: Freshness::Fresh,
            time_quality: TimeQuality::HostReceive,
            value: DecimalValue::parse("-12.043").unwrap(),
        }
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
        assert_eq!(crc32(&[]), 0);
    }

    #[test]
    fn every_record_round_trips_through_a_frame() {
        let records = [
            Record::Header(Header {
                store_id: 7,
                first_gseq: 1,
                created_ns: -5,
            }),
            Record::Series(SeriesDef {
                sidx: 2,
                next_seq: 41,
                key: key(),
            }),
            Record::Data(data()),
        ];
        for r in records {
            let body = match &r {
                Record::Header(h) => encode_header(h),
                Record::Series(s) => encode_series(s),
                Record::Data(d) => encode_data(d),
            };
            let mut framed = Vec::new();
            push_frame(&mut framed, &body);
            let (got, used) = take_frame(&framed).unwrap();
            assert_eq!(used, framed.len());
            assert_eq!(decode(got), Some(r));
        }
    }

    #[test]
    fn a_unit_less_series_round_trips() {
        let mut k = key();
        k.unit = None;
        let d = SeriesDef {
            sidx: 0,
            next_seq: 1,
            key: k,
        };
        assert_eq!(decode(&encode_series(&d)), Some(Record::Series(d.clone())));
    }

    #[test]
    fn the_longest_series_definition_fits_a_frame() {
        let long = "a".repeat(Ident::MAX_BYTES);
        let d = SeriesDef {
            sidx: u32::MAX,
            next_seq: u64::MAX,
            key: SeriesKey {
                instrument: Ident::new(&long).unwrap(),
                source: Ident::new(&long).unwrap(),
                quantity: Ident::new(&long).unwrap(),
                unit: Some(Unit::new(&"u".repeat(Unit::MAX_BYTES)).unwrap()),
            },
        };
        let body = encode_series(&d);
        assert!(body.len() <= MAX_BODY, "{}", body.len());
        assert_eq!(decode(&body), Some(Record::Series(d)));
    }

    #[test]
    fn every_single_bit_flip_in_a_frame_is_refused() {
        let mut framed = Vec::new();
        push_frame(&mut framed, &encode_data(&data()));
        for byte in 0..framed.len() {
            for bit in 0..8 {
                let mut bad = framed.clone();
                bad[byte] ^= 1 << bit;
                let got = take_frame(&bad).ok().and_then(|(b, _)| decode(b));
                assert_eq!(got, None, "byte {byte} bit {bit}");
            }
        }
    }

    #[test]
    fn every_truncation_is_incomplete_and_zero_fill_is_a_bad_length() {
        let mut framed = Vec::new();
        push_frame(&mut framed, &encode_data(&data()));
        for n in 0..framed.len() {
            assert_eq!(take_frame(&framed[..n]), Err(FrameStop::Incomplete), "{n}");
        }
        assert_eq!(take_frame(&[0; 64]), Err(FrameStop::BadLength));
    }

    #[test]
    fn a_body_with_a_bad_value_or_trailing_bytes_does_not_decode() {
        let mut body = encode_data(&data());
        body.push(0);
        assert_eq!(decode(&body), None);
        let mut d = encode_data(&data());
        // Break the value text (the last byte becomes a letter).
        let last = d.len() - 1;
        d[last] = b'x';
        assert_eq!(decode(&d), None);
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&[99, 1, 2, 3]), None);
    }
}
