//! The `saw-obs/1` entry: types, encoder and decoder.
//!
//! The field table, byte order and rules are in `docs/flynnos-alignment.md`,
//! section 5. This module is the code form of that table. Choices where the
//! table is silent are listed in the crate docs.

use sawbones_instrument::TimeSource;
use sawbones_reading::{
    DecimalValue, Reading, TimestampQuality, Transport, Trust, Unit, UnitBasis, UtcNanos,
};
use thiserror::Error;

use crate::NodeId;

/// The format version this code writes and reads.
pub const VERSION: u8 = 1;
/// Bytes of the fixed-width fields (fields 1 to 12), without length bytes.
pub const FIXED_BYTES: usize = 51;
/// Longest `src`, `qty` and `val`.
pub const TEXT_MAX: usize = 64;
/// Longest `unit`.
pub const UNIT_MAX: usize = 16;
/// Smallest valid entry: fixed part, four length bytes, and one byte each in
/// `src`, `qty` and `val`.
pub const MIN_ENTRY_BYTES: usize = FIXED_BYTES + 4 + 3;
/// Largest valid entry: fixed part, four length bytes and every string full.
pub const MAX_ENTRY_BYTES: usize = FIXED_BYTES + 4 + 3 * TEXT_MAX + UNIT_MAX;

/// Stands for "no source timestamp" on the wire.
const T_DEV_NONE: i64 = i64::MIN;
/// Stands for "uncertainty unknown" on the wire.
const UNC_UNKNOWN: u32 = u32::MAX;
/// The only flag bit in version 1.
const FLAG_HELD: u8 = 0b0000_0001;

/// A string field of the entry, named in errors instead of quoting its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    /// `src`
    Src,
    /// `qty`
    Qty,
    /// `val`
    Val,
    /// `unit`
    Unit,
}

impl std::fmt::Display for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Field::Src => "src",
            Field::Qty => "qty",
            Field::Val => "val",
            Field::Unit => "unit",
        })
    }
}

/// Field 6, time quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeQuality {
    /// 0: the host stamped the receive time.
    HostReceive,
    /// 1: a retained message replayed by the source.
    RetainedReplay,
    /// 2: the source's own clock.
    SourceClock,
}

impl TimeQuality {
    /// The wire code.
    pub const fn code(self) -> u8 {
        match self {
            TimeQuality::HostReceive => 0,
            TimeQuality::RetainedReplay => 1,
            TimeQuality::SourceClock => 2,
        }
    }

    /// The variant for a wire code, or `None`.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(TimeQuality::HostReceive),
            1 => Some(TimeQuality::RetainedReplay),
            2 => Some(TimeQuality::SourceClock),
            _ => None,
        }
    }
}

/// The wire code of a clock source (field 8).
pub const fn time_source_code(source: TimeSource) -> u8 {
    match source {
        TimeSource::Unknown => 0,
        TimeSource::RealTimeClock => 1,
        TimeSource::NetworkTime => 2,
        TimeSource::Gnss => 3,
    }
}

/// The clock source for a wire code, or `None`.
pub const fn time_source_from_code(code: u8) -> Option<TimeSource> {
    match code {
        0 => Some(TimeSource::Unknown),
        1 => Some(TimeSource::RealTimeClock),
        2 => Some(TimeSource::NetworkTime),
        3 => Some(TimeSource::Gnss),
        _ => None,
    }
}

/// The wire code of a tier (field 10), information only.
pub const fn tier_code(tier: Trust) -> u8 {
    match tier {
        Trust::Unverified => 0,
        Trust::AgentInferred => 1,
        Trust::Documented => 2,
        Trust::OperatorAttested => 3,
        Trust::Measured => 4,
    }
}

/// The tier for a wire code, or `None`.
pub const fn tier_from_code(code: u8) -> Option<Trust> {
    match code {
        0 => Some(Trust::Unverified),
        1 => Some(Trust::AgentInferred),
        2 => Some(Trust::Documented),
        3 => Some(Trust::OperatorAttested),
        4 => Some(Trust::Measured),
        _ => None,
    }
}

/// The wire code of a unit basis (field 11).
pub const fn unit_basis_code(basis: UnitBasis) -> u8 {
    match basis {
        UnitBasis::Unknown => 0,
        UnitBasis::InferredFromName => 1,
        UnitBasis::DeclaredBySource => 2,
    }
}

/// The unit basis for a wire code, or `None`.
pub const fn unit_basis_from_code(code: u8) -> Option<UnitBasis> {
    match code {
        0 => Some(UnitBasis::Unknown),
        1 => Some(UnitBasis::InferredFromName),
        2 => Some(UnitBasis::DeclaredBySource),
        _ => None,
    }
}

/// The wire code of a transport (field 12), or `None` for a transport added
/// to `sawbones-reading` after this format version.
pub const fn transport_code(transport: Transport) -> Option<u8> {
    match transport {
        Transport::Mqtt => Some(0),
        Transport::Serial => Some(1),
        Transport::Sysfs => Some(2),
        Transport::Ble => Some(3),
        Transport::Http => Some(4),
        Transport::Command => Some(5),
        // `Transport` is non-exhaustive: a new transport needs a new `v`.
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

/// The transport for a wire code, or `None`.
pub const fn transport_from_code(code: u8) -> Option<Transport> {
    match code {
        0 => Some(Transport::Mqtt),
        1 => Some(Transport::Serial),
        2 => Some(Transport::Sysfs),
        3 => Some(Transport::Ble),
        4 => Some(Transport::Http),
        5 => Some(Transport::Command),
        _ => None,
    }
}

/// Why an entry could not be built. No variant carries outside text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BuildError {
    /// A string is longer than its cap. Never truncated.
    #[error("{0} is longer than the envelope allows")]
    TooLong(Field),
    /// `src`, `qty` or `val` is empty, or `unit` was given as an empty string
    /// (use `None` for "not known").
    #[error("{0} is empty")]
    Empty(Field),
    /// A character outside the field's allowed set (non-ASCII in `src`, `qty`
    /// or `val`; the `Unit` rule for `unit`).
    #[error("{0} has a character the envelope does not allow")]
    BadCharacter(Field),
    /// `val` is not a plain decimal number that fits a finite double.
    #[error("val is not a plain decimal number")]
    BadValue,
    /// The source timestamp equals the reserved "none" value (minimum `i64`).
    #[error("the source timestamp is the reserved none value")]
    SourceTimeReserved,
    /// The uncertainty equals the reserved "unknown" value (maximum `u32`).
    #[error("the time uncertainty is the reserved unknown value")]
    UncertaintyReserved,
    /// The reading's transport has no code in this format version.
    #[error("the transport has no code in this format version")]
    UnsupportedTransport,
}

/// Why bytes are not a valid entry. No variant carries outside text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DecodeError {
    /// The input ended inside a field.
    #[error("the entry is cut short")]
    Truncated,
    /// `v` is not 1.
    #[error("unknown format version")]
    UnknownVersion,
    /// Unknown `tq` code.
    #[error("unknown time quality code")]
    UnknownTimeQuality,
    /// Unknown `tsrc` code.
    #[error("unknown time source code")]
    UnknownTimeSource,
    /// A reserved flag bit is set.
    #[error("a reserved flag bit is set")]
    ReservedFlagBits,
    /// Unknown `tier` code.
    #[error("unknown tier code")]
    UnknownTier,
    /// Unknown `ub` code.
    #[error("unknown unit basis code")]
    UnknownUnitBasis,
    /// Unknown `tr` code.
    #[error("unknown transport code")]
    UnknownTransport,
    /// A string's length byte is over its cap.
    #[error("{0} is over its length cap")]
    TooLong(Field),
    /// `src`, `qty` or `val` has length zero.
    #[error("{0} is empty")]
    Empty(Field),
    /// A byte outside the field's allowed set (including any byte over 127).
    #[error("{0} has a byte the envelope does not allow")]
    BadCharacter(Field),
    /// `val` is not a plain decimal number that fits a finite double.
    #[error("val is not a plain decimal number")]
    BadValue,
    /// Bytes remain after the last field.
    #[error("bytes follow the last field")]
    TrailingBytes,
    /// Re-encoding the decoded entry gave different bytes. Cannot happen when
    /// the checks above are complete; kept as a second line of defence.
    #[error("the bytes are not the one valid encoding")]
    NotCanonical,
}

/// The values of an entry, before validation. Build an [`Entry`] from it with
/// [`Entry::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryParts {
    /// Field 2.
    pub node: NodeId,
    /// Field 3.
    pub seq: u64,
    /// Field 4.
    pub t_rx: UtcNanos,
    /// Field 5; `None` is "none".
    pub t_dev: Option<UtcNanos>,
    /// Field 6.
    pub tq: TimeQuality,
    /// Field 7 in milliseconds; `None` is "unknown".
    pub t_unc_ms: Option<u32>,
    /// Field 8.
    pub tsrc: TimeSource,
    /// Field 9, bit 0.
    pub held: bool,
    /// Field 10.
    pub tier: Trust,
    /// Field 11.
    pub ub: UnitBasis,
    /// Field 12.
    pub tr: Transport,
    /// Field 13.
    pub src: String,
    /// Field 14.
    pub qty: String,
    /// Field 15.
    pub val: String,
    /// Field 16; `None` is "not known".
    pub unit: Option<String>,
}

/// One export entry. Holds only fixed-width numbers, codes and short checked
/// ASCII strings, and no `WorldText`. Fields are private: an `Entry` exists
/// only if it is valid, so [`Entry::encode`] cannot fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    node: NodeId,
    seq: u64,
    t_rx: i64,
    t_dev: Option<i64>,
    tq: TimeQuality,
    t_unc_ms: Option<u32>,
    tsrc: TimeSource,
    held: bool,
    tier: Trust,
    ub: UnitBasis,
    tr: Transport,
    src: String,
    qty: String,
    val: String,
    unit: Option<String>,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/')
}

fn check_ident(field: Field, s: &str) -> Result<(), BuildError> {
    if s.is_empty() {
        return Err(BuildError::Empty(field));
    }
    if s.len() > TEXT_MAX {
        return Err(BuildError::TooLong(field));
    }
    if !s.bytes().all(is_ident_byte) {
        return Err(BuildError::BadCharacter(field));
    }
    Ok(())
}

impl Entry {
    /// Validates `parts` and builds the entry.
    pub fn new(parts: EntryParts) -> Result<Self, BuildError> {
        check_ident(Field::Src, &parts.src)?;
        check_ident(Field::Qty, &parts.qty)?;
        if parts.val.is_empty() {
            return Err(BuildError::Empty(Field::Val));
        }
        if parts.val.len() > TEXT_MAX {
            return Err(BuildError::TooLong(Field::Val));
        }
        if !parts.val.is_ascii() || DecimalValue::parse(&parts.val).is_err() {
            return Err(BuildError::BadValue);
        }
        if let Some(unit) = &parts.unit {
            if unit.is_empty() {
                return Err(BuildError::Empty(Field::Unit));
            }
            if unit.len() > UNIT_MAX {
                return Err(BuildError::TooLong(Field::Unit));
            }
            // The unit follows the rule of `sawbones_reading::Unit`: UTF-8,
            // no whitespace, control character, angle bracket or backslash.
            if Unit::new(unit).is_err() {
                return Err(BuildError::BadCharacter(Field::Unit));
            }
        }
        if parts.t_dev.map(UtcNanos::as_unix_nanos) == Some(T_DEV_NONE) {
            return Err(BuildError::SourceTimeReserved);
        }
        if parts.t_unc_ms == Some(UNC_UNKNOWN) {
            return Err(BuildError::UncertaintyReserved);
        }
        if transport_code(parts.tr).is_none() {
            return Err(BuildError::UnsupportedTransport);
        }
        let EntryParts {
            node,
            seq,
            t_rx,
            t_dev,
            tq,
            t_unc_ms,
            tsrc,
            held,
            tier,
            ub,
            tr,
            src,
            qty,
            val,
            unit,
        } = parts;
        Ok(Self {
            node,
            seq,
            t_rx: t_rx.as_unix_nanos(),
            t_dev: t_dev.map(UtcNanos::as_unix_nanos),
            tq,
            t_unc_ms,
            tsrc,
            held,
            tier,
            ub,
            tr,
            src,
            qty,
            val,
            unit,
        })
    }

    /// Builds an entry from a host [`Reading`]. This is the only way readings
    /// enter the export, and it reads only the reading's parsed, validated
    /// fields: never its provenance text (topic, raw payload, endpoint).
    ///
    /// `held` sets flag bit 0. It is for a caller that already held `t_rx`
    /// at an earlier value; the outbox does this itself, so most callers pass
    /// `false`. A field that does not fit the envelope is a typed error and is
    /// never truncated or altered.
    pub fn from_reading(
        node: NodeId,
        seq: u64,
        reading: &Reading,
        tsrc: TimeSource,
        held: bool,
    ) -> Result<Self, BuildError> {
        let (tq, t_unc_ms) = match reading.timestamp_quality() {
            TimestampQuality::HostReceive { uncertainty_ns } => (
                TimeQuality::HostReceive,
                uncertainty_ms(Some(uncertainty_ns)),
            ),
            TimestampQuality::HostReceiveRetained => (TimeQuality::RetainedReplay, None),
            TimestampQuality::SourceClock { uncertainty_ns } => {
                (TimeQuality::SourceClock, uncertainty_ms(uncertainty_ns))
            }
        };
        Self::new(EntryParts {
            node,
            seq,
            t_rx: reading.received_at(),
            t_dev: reading.source_timestamp(),
            tq,
            t_unc_ms,
            tsrc,
            held,
            tier: reading.trust(),
            ub: reading.unit_basis(),
            tr: reading.provenance().transport,
            src: reading.source_id().as_str().to_owned(),
            qty: reading.quantity().as_str().to_owned(),
            val: reading.value().text().to_owned(),
            unit: reading.unit().map(|u| u.as_str().to_owned()),
        })
    }

    /// Holds `t_rx` at `floor` when it is lower, and sets flag bit 0.
    pub(crate) fn hold_to(&mut self, floor: i64) {
        if self.t_rx < floor {
            self.t_rx = floor;
            self.held = true;
        }
    }

    /// Field 2.
    pub fn node(&self) -> &NodeId {
        &self.node
    }
    /// Field 3.
    pub fn seq(&self) -> u64 {
        self.seq
    }
    /// Field 4.
    pub fn t_rx(&self) -> UtcNanos {
        UtcNanos::from_unix_nanos(self.t_rx)
    }
    /// Field 5.
    pub fn t_dev(&self) -> Option<UtcNanos> {
        self.t_dev.map(UtcNanos::from_unix_nanos)
    }
    /// Field 6.
    pub fn tq(&self) -> TimeQuality {
        self.tq
    }
    /// Field 7 in milliseconds; `None` is "unknown".
    pub fn t_unc_ms(&self) -> Option<u32> {
        self.t_unc_ms
    }
    /// Field 8.
    pub fn tsrc(&self) -> TimeSource {
        self.tsrc
    }
    /// Field 9, bit 0: `t_rx` was held at the previous value.
    pub fn held(&self) -> bool {
        self.held
    }
    /// Field 10.
    pub fn tier(&self) -> Trust {
        self.tier
    }
    /// Field 11.
    pub fn ub(&self) -> UnitBasis {
        self.ub
    }
    /// Field 12.
    pub fn tr(&self) -> Transport {
        self.tr
    }
    /// Field 13.
    pub fn src(&self) -> &str {
        &self.src
    }
    /// Field 14.
    pub fn qty(&self) -> &str {
        &self.qty
    }
    /// Field 15.
    pub fn val(&self) -> &str {
        &self.val
    }
    /// Field 16; `None` when the length is 0.
    pub fn unit(&self) -> Option<&str> {
        self.unit.as_deref()
    }

    /// Length of the encoding in bytes.
    pub fn encoded_len(&self) -> usize {
        FIXED_BYTES
            + 4
            + self.src.len()
            + self.qty.len()
            + self.val.len()
            + self.unit.as_deref().map_or(0, str::len)
    }

    /// The one valid encoding. Fields in table order, integers big-endian.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len());
        out.push(VERSION);
        out.extend_from_slice(self.node.as_bytes());
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.t_rx.to_be_bytes());
        out.extend_from_slice(&self.t_dev.unwrap_or(T_DEV_NONE).to_be_bytes());
        out.push(self.tq.code());
        out.extend_from_slice(&self.t_unc_ms.unwrap_or(UNC_UNKNOWN).to_be_bytes());
        out.push(time_source_code(self.tsrc));
        out.push(if self.held { FLAG_HELD } else { 0 });
        out.push(tier_code(self.tier));
        out.push(unit_basis_code(self.ub));
        // Entry::new and decode both refuse a transport without a code.
        out.push(transport_code(self.tr).unwrap_or(0));
        push_string(&mut out, &self.src);
        push_string(&mut out, &self.qty);
        push_string(&mut out, &self.val);
        push_string(&mut out, self.unit.as_deref().unwrap_or(""));
        out
    }

    /// Decodes one entry from exactly `bytes`.
    ///
    /// Refuses an unknown version, unknown codes, reserved flag bits,
    /// over-cap strings, bad characters, trailing bytes, and any input whose
    /// re-encoding differs. Never panics, whatever the input. This is the
    /// function to fuzz.
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader { bytes, pos: 0 };
        if r.u8()? != VERSION {
            return Err(DecodeError::UnknownVersion);
        }
        let node = NodeId::from_bytes(r.array::<16>()?);
        let seq = u64::from_be_bytes(r.array()?);
        let t_rx = i64::from_be_bytes(r.array()?);
        let t_dev_raw = i64::from_be_bytes(r.array()?);
        let tq = TimeQuality::from_code(r.u8()?).ok_or(DecodeError::UnknownTimeQuality)?;
        let unc_raw = u32::from_be_bytes(r.array()?);
        let tsrc = time_source_from_code(r.u8()?).ok_or(DecodeError::UnknownTimeSource)?;
        let flags = r.u8()?;
        if flags & !FLAG_HELD != 0 {
            return Err(DecodeError::ReservedFlagBits);
        }
        let tier = tier_from_code(r.u8()?).ok_or(DecodeError::UnknownTier)?;
        let ub = unit_basis_from_code(r.u8()?).ok_or(DecodeError::UnknownUnitBasis)?;
        let tr = transport_from_code(r.u8()?).ok_or(DecodeError::UnknownTransport)?;
        let src = r.text(Field::Src, TEXT_MAX)?;
        let qty = r.text(Field::Qty, TEXT_MAX)?;
        let val = r.text(Field::Val, TEXT_MAX)?;
        let unit = r.text(Field::Unit, UNIT_MAX)?;
        if r.pos != bytes.len() {
            return Err(DecodeError::TrailingBytes);
        }
        for (field, s) in [(Field::Src, &src), (Field::Qty, &qty)] {
            if s.is_empty() {
                return Err(DecodeError::Empty(field));
            }
            if !s.bytes().all(is_ident_byte) {
                return Err(DecodeError::BadCharacter(field));
            }
        }
        if val.is_empty() {
            return Err(DecodeError::Empty(Field::Val));
        }
        if !val.is_ascii() {
            return Err(DecodeError::BadCharacter(Field::Val));
        }
        if DecimalValue::parse(&val).is_err() {
            return Err(DecodeError::BadValue);
        }
        if !unit.is_empty() && Unit::new(&unit).is_err() {
            return Err(DecodeError::BadCharacter(Field::Unit));
        }
        let entry = Self {
            node,
            seq,
            t_rx,
            t_dev: (t_dev_raw != T_DEV_NONE).then_some(t_dev_raw),
            tq,
            t_unc_ms: (unc_raw != UNC_UNKNOWN).then_some(unc_raw),
            tsrc,
            held: flags & FLAG_HELD != 0,
            tier,
            ub,
            tr,
            src,
            qty,
            val,
            unit: (!unit.is_empty()).then_some(unit),
        };
        if entry.encode() != bytes {
            return Err(DecodeError::NotCanonical);
        }
        Ok(entry)
    }
}

fn push_string(out: &mut Vec<u8>, s: &str) {
    // Every string is at most 64 bytes, checked at construction.
    out.push(u8::try_from(s.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(s.as_bytes());
}

/// Rounds nanoseconds up to whole milliseconds, so the stated uncertainty is
/// never smaller than the real one. A value that does not fit below the
/// reserved maximum becomes "unknown".
fn uncertainty_ms(ns: Option<u64>) -> Option<u32> {
    let ns = ns?;
    let ms = ns / 1_000_000 + u64::from(ns % 1_000_000 != 0);
    u32::try_from(ms).ok().filter(|m| *m != UNC_UNKNOWN)
}

/// A bounds-checked cursor: no indexing, so no panic on short input.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.pos.checked_add(n).ok_or(DecodeError::Truncated)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(DecodeError::Truncated)?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        self.take(1)?.first().copied().ok_or(DecodeError::Truncated)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        self.take(N)?.try_into().map_err(|_| DecodeError::Truncated)
    }

    /// Reads a length byte (a count of bytes) and that many bytes. The cap is
    /// checked before the bytes are read. Every field but `unit` is ASCII;
    /// `unit` must be valid UTF-8 (the rule for its characters is applied by
    /// the caller).
    fn text(&mut self, field: Field, cap: usize) -> Result<String, DecodeError> {
        let len = usize::from(self.u8()?);
        if len > cap {
            return Err(DecodeError::TooLong(field));
        }
        let raw = self.take(len)?;
        if field != Field::Unit && !raw.is_ascii() {
            return Err(DecodeError::BadCharacter(field));
        }
        String::from_utf8(raw.to_vec()).map_err(|_| DecodeError::BadCharacter(field))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compile-level check that an entry holds no outside text: every field is
    /// named with its concrete type, and the pattern has no `..`, so adding a
    /// field of any other type (such as the untrusted-text wrapper) stops this
    /// from compiling and forces a review.
    #[test]
    fn every_field_of_an_entry_has_a_known_plain_type() {
        let entry = Entry::new(EntryParts {
            node: NodeId::from_bytes([1; 16]),
            seq: 0,
            t_rx: UtcNanos::from_unix_nanos(0),
            t_dev: None,
            tq: TimeQuality::HostReceive,
            t_unc_ms: None,
            tsrc: TimeSource::Unknown,
            held: false,
            tier: Trust::Unverified,
            ub: UnitBasis::Unknown,
            tr: Transport::Mqtt,
            src: "a/b".to_owned(),
            qty: "q".to_owned(),
            val: "1".to_owned(),
            unit: None,
        })
        .unwrap();
        let Entry {
            node,
            seq,
            t_rx,
            t_dev,
            tq,
            t_unc_ms,
            tsrc,
            held,
            tier,
            ub,
            tr,
            src,
            qty,
            val,
            unit,
        } = entry;
        let _: (NodeId, u64, i64, Option<i64>, TimeQuality) = (node, seq, t_rx, t_dev, tq);
        let _: (Option<u32>, TimeSource, bool, Trust, UnitBasis) = (t_unc_ms, tsrc, held, tier, ub);
        let _: (Transport, String, String, String, Option<String>) = (tr, src, qty, val, unit);
    }

    #[test]
    fn the_size_constants_add_up() {
        assert_eq!(FIXED_BYTES, 1 + 16 + 8 + 8 + 8 + 1 + 4 + 1 + 1 + 1 + 1 + 1);
        assert_eq!(MIN_ENTRY_BYTES, 58);
        assert_eq!(MAX_ENTRY_BYTES, 263);
    }
}
