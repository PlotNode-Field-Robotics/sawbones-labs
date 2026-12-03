//! The LD2410C report frame: layout, validation and the typed [`Report`].
//!
//! Layout (little-endian), from the vendor protocol document
//! (<https://www.sudo.is/docs/esphome/components/ld2410/HLK-LD2410C_Serial_communication_protocol_v1.00.pdf>,
//! v1.00, a mirror kept by the ESPHome project) and cross-checked against
//! ESPHome's decoder
//! (<https://github.com/esphome/esphome/blob/dev/esphome/components/ld2410/ld2410.cpp>):
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 4 | header `F4 F3 F2 F1` |
//! | 4 | 2 | length of the data between the length field and the trailer |
//! | 6 | 1 | data type: `0x02` basic, `0x01` engineering |
//! | 7 | 1 | head `0xAA` |
//! | 8 | 1 | target state: 0 none, 1 moving, 2 stationary, 3 both |
//! | 9 | 2 | moving distance, cm |
//! | 11 | 1 | moving energy |
//! | 12 | 2 | stationary distance, cm |
//! | 14 | 1 | stationary energy |
//! | 15 | 2 | detection distance, cm |
//! | 17 | | engineering only: max moving gate N, max stationary gate N, N+1 moving energies, N+1 stationary energies, then retained bytes |
//! | end-6 | 1 | tail `0x55` |
//! | end-5 | 1 | check byte `0x00` |
//! | end-4 | 4 | trailer `F8 F7 F6 F5` |
//!
//! The data length is 13 for a basic frame. The vendor example engineering
//! frame has length 35: gates 0 to 8 (nine of each) and two retained bytes
//! (ESPHome reads them as a light level and an output-pin state; that is
//! unverified here and they are not decoded).

use std::fmt::Write as _;

/// The four bytes that start every report frame.
pub const HEADER: [u8; 4] = [0xF4, 0xF3, 0xF2, 0xF1];
/// The four bytes that end every report frame.
pub const TRAILER: [u8; 4] = [0xF8, 0xF7, 0xF6, 0xF5];
/// Most data bytes (the length field's value) a frame may declare. The
/// largest known frame is 35. Anything above this is treated as junk.
pub const MAX_DATA_LEN: usize = 48;
/// Most bytes in a whole frame: header, length field, data and trailer.
pub const MAX_FRAME_LEN: usize = HEADER.len() + 2 + MAX_DATA_LEN + TRAILER.len();
/// Highest energy value accepted. The document gives the sensitivity range
/// as 0 to 100 and does not state a range for reported energies, so a
/// larger energy is treated as malformed (to verify on hardware).
pub const MAX_ENERGY: u8 = 100;
/// Highest distance gate number accepted: the module has gates 0 to 8.
pub const MAX_GATE: u8 = 8;

const DATA_TYPE_ENGINEERING: u8 = 0x01;
const DATA_TYPE_BASIC: u8 = 0x02;
const HEAD: u8 = 0xAA;
const TAIL: u8 = 0x55;
const CHECK: u8 = 0x00;
/// Data length of a basic frame: type, head, nine target bytes, tail, check.
const BASIC_DATA_LEN: usize = 13;
/// Bytes before the per-gate energies in engineering data: type, head, nine
/// target bytes, two gate-count bytes. The tail and check come after.
const ENGINEERING_FIXED_LEN: usize = 13;
const TAIL_CHECK_LEN: usize = 2;

/// Why a frame was rejected. Carries no text from the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum FrameError {
    /// Fewer bytes than the frame declares (or than the smallest frame).
    #[error("frame is truncated")]
    Truncated,
    /// Bytes remain after the frame (one-shot parsing only).
    #[error("bytes follow the frame")]
    TrailingBytes,
    /// The first four bytes are not the report header.
    #[error("frame header is wrong")]
    BadHeader,
    /// The declared data length is zero-sized or above [`MAX_DATA_LEN`].
    #[error("declared length is out of range")]
    LengthOutOfRange,
    /// The declared length does not fit the frame's data type.
    #[error("declared length does not match the data type")]
    LengthMismatch,
    /// The last four bytes are not the trailer.
    #[error("frame trailer is wrong")]
    BadTrailer,
    /// The data type is not 0x01 or 0x02.
    #[error("data type is not known")]
    UnknownDataType,
    /// The head byte is not 0xAA.
    #[error("head byte is wrong")]
    BadHead,
    /// The tail byte is not 0x55.
    #[error("tail byte is wrong")]
    BadTail,
    /// The check byte is not 0x00.
    #[error("check byte is wrong")]
    BadCheck,
    /// The target state is not 0 to 3 (larger values are not documented for
    /// report frames).
    #[error("target state is not known")]
    BadTargetState,
    /// An energy is above [`MAX_ENERGY`]. Never clamped.
    #[error("energy is out of range")]
    EnergyOutOfRange,
    /// A maximum gate number is above [`MAX_GATE`].
    #[error("gate count is out of range")]
    BadGateCount,
}

impl FrameError {
    /// A short fixed code for this error, safe to log or carry anywhere.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Truncated => "truncated",
            Self::TrailingBytes => "trailing_bytes",
            Self::BadHeader => "bad_header",
            Self::LengthOutOfRange => "length_out_of_range",
            Self::LengthMismatch => "length_mismatch",
            Self::BadTrailer => "bad_trailer",
            Self::UnknownDataType => "unknown_data_type",
            Self::BadHead => "bad_head",
            Self::BadTail => "bad_tail",
            Self::BadCheck => "bad_check",
            Self::BadTargetState => "bad_target_state",
            Self::EnergyOutOfRange => "energy_out_of_range",
            Self::BadGateCount => "bad_gate_count",
        }
    }
}

/// What the radar says it sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetState {
    /// No target (0x00).
    None,
    /// A moving target (0x01).
    Moving,
    /// A stationary target (0x02).
    Stationary,
    /// Both a moving and a stationary target (0x03).
    Both,
}

impl TargetState {
    /// Whether a moving target is reported.
    pub const fn has_moving(self) -> bool {
        matches!(self, Self::Moving | Self::Both)
    }

    /// Whether a stationary target is reported.
    pub const fn has_stationary(self) -> bool {
        matches!(self, Self::Stationary | Self::Both)
    }

    /// Whether any target is reported.
    pub const fn is_present(self) -> bool {
        !matches!(self, Self::None)
    }

    const fn from_byte(b: u8) -> Result<Self, FrameError> {
        match b {
            0 => Ok(Self::None),
            1 => Ok(Self::Moving),
            2 => Ok(Self::Stationary),
            3 => Ok(Self::Both),
            _ => Err(FrameError::BadTargetState),
        }
    }
}

/// Per-gate energies from an engineering frame. Each list holds the energies
/// for gates 0 to N (so N+1 entries, at most nine), each 0 to 100.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateEnergies {
    /// Moving energy per gate, gate 0 first.
    pub moving: Vec<u8>,
    /// Stationary energy per gate, gate 0 first.
    pub stationary: Vec<u8>,
}

/// One validated report frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The target state.
    pub target_state: TargetState,
    /// Moving target distance, centimetres.
    pub moving_distance_cm: u16,
    /// Moving target energy, 0 to 100.
    pub moving_energy: u8,
    /// Stationary target distance, centimetres.
    pub stationary_distance_cm: u16,
    /// Stationary target energy, 0 to 100.
    pub stationary_energy: u8,
    /// Detection distance, centimetres.
    pub detection_distance_cm: u16,
    /// Per-gate energies, present only in engineering frames.
    pub gates: Option<GateEnergies>,
    raw: Vec<u8>,
}

impl Report {
    /// The whole frame exactly as received, header to trailer.
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// The raw frame as upper-case hex pairs separated by spaces.
    pub fn raw_hex(&self) -> String {
        hex(&self.raw)
    }

    /// Whether this was an engineering-mode frame.
    pub fn is_engineering(&self) -> bool {
        self.gates.is_some()
    }
}

/// Upper-case hex pairs separated by spaces.
pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len().saturating_mul(3));
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        // Writing to a String cannot fail.
        let _ = write!(s, "{b:02X}");
    }
    s
}

fn byte(data: &[u8], i: usize) -> Result<u8, FrameError> {
    data.get(i).copied().ok_or(FrameError::LengthMismatch)
}

fn word(data: &[u8], i: usize) -> Result<u16, FrameError> {
    let lo = byte(data, i)?;
    let hi = byte(data, i.saturating_add(1))?;
    Ok(u16::from_le_bytes([lo, hi]))
}

fn energy(data: &[u8], i: usize) -> Result<u8, FrameError> {
    let e = byte(data, i)?;
    if e > MAX_ENERGY {
        return Err(FrameError::EnergyOutOfRange);
    }
    Ok(e)
}

/// The total frame length a buffer starting with a valid header declares, or
/// an error if the header or length is unusable. `Truncated` if fewer than
/// six bytes are available.
pub(crate) fn declared_total(buf: &[u8]) -> Result<usize, FrameError> {
    if buf.len() < HEADER.len() {
        return Err(FrameError::Truncated);
    }
    if buf.get(..HEADER.len()) != Some(&HEADER[..]) {
        return Err(FrameError::BadHeader);
    }
    let len = usize::from(word(buf, HEADER.len()).map_err(|_| FrameError::Truncated)?);
    if len == 0 || len > MAX_DATA_LEN {
        return Err(FrameError::LengthOutOfRange);
    }
    Ok(HEADER.len() + 2 + len + TRAILER.len())
}

/// Parses exactly one frame from `bytes`: header to trailer, nothing before
/// and nothing after. Pure, never panics, and keeps no state; suitable as a
/// fuzz target.
pub fn parse_frame(bytes: &[u8]) -> Result<Report, FrameError> {
    let total = declared_total(bytes)?;
    match bytes.len().cmp(&total) {
        std::cmp::Ordering::Less => return Err(FrameError::Truncated),
        std::cmp::Ordering::Greater => return Err(FrameError::TrailingBytes),
        std::cmp::Ordering::Equal => {}
    }
    if bytes.get(total - TRAILER.len()..) != Some(&TRAILER[..]) {
        return Err(FrameError::BadTrailer);
    }
    let data = bytes
        .get(HEADER.len() + 2..total - TRAILER.len())
        .ok_or(FrameError::Truncated)?;
    let data_type = byte(data, 0)?;
    let gates_expected = match data_type {
        DATA_TYPE_BASIC => {
            if data.len() != BASIC_DATA_LEN {
                return Err(FrameError::LengthMismatch);
            }
            false
        }
        DATA_TYPE_ENGINEERING => {
            if data.len() < ENGINEERING_FIXED_LEN + 2 + TAIL_CHECK_LEN {
                return Err(FrameError::LengthMismatch);
            }
            true
        }
        _ => return Err(FrameError::UnknownDataType),
    };
    if byte(data, 1)? != HEAD {
        return Err(FrameError::BadHead);
    }
    let target_state = TargetState::from_byte(byte(data, 2)?)?;
    let moving_distance_cm = word(data, 3)?;
    let moving_energy = energy(data, 5)?;
    let stationary_distance_cm = word(data, 6)?;
    let stationary_energy = energy(data, 8)?;
    let detection_distance_cm = word(data, 9)?;

    let tail_at = data.len() - TAIL_CHECK_LEN;
    let gates = if gates_expected {
        let max_moving = byte(data, 11)?;
        let max_stationary = byte(data, 12)?;
        if max_moving > MAX_GATE || max_stationary > MAX_GATE {
            return Err(FrameError::BadGateCount);
        }
        let n_moving = usize::from(max_moving) + 1;
        let n_stationary = usize::from(max_stationary) + 1;
        let moving_at = ENGINEERING_FIXED_LEN;
        let stationary_at = moving_at + n_moving;
        let gates_end = stationary_at + n_stationary;
        // Retained bytes (any number, possibly none) sit between the gate
        // energies and the tail.
        if gates_end > tail_at {
            return Err(FrameError::LengthMismatch);
        }
        let mut moving = Vec::with_capacity(n_moving);
        for i in 0..n_moving {
            moving.push(energy(data, moving_at + i)?);
        }
        let mut stationary = Vec::with_capacity(n_stationary);
        for i in 0..n_stationary {
            stationary.push(energy(data, stationary_at + i)?);
        }
        Some(GateEnergies { moving, stationary })
    } else {
        None
    };

    if byte(data, tail_at)? != TAIL {
        return Err(FrameError::BadTail);
    }
    if byte(data, tail_at + 1)? != CHECK {
        return Err(FrameError::BadCheck);
    }
    Ok(Report {
        target_state,
        moving_distance_cm,
        moving_energy,
        stationary_distance_cm,
        stationary_energy,
        detection_distance_cm,
        gates,
        raw: bytes.to_vec(),
    })
}
