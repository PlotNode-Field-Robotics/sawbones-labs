//! Synthetic frames for the tests. Nothing here was captured from a module.
#![allow(dead_code, clippy::too_many_arguments)]

pub const HEADER: [u8; 4] = [0xF4, 0xF3, 0xF2, 0xF1];
pub const TRAILER: [u8; 4] = [0xF8, 0xF7, 0xF6, 0xF5];

/// Wraps `data` in header, little-endian length and trailer.
pub fn frame(data: &[u8]) -> Vec<u8> {
    let mut f = HEADER.to_vec();
    f.extend_from_slice(&(data.len() as u16).to_le_bytes());
    f.extend_from_slice(data);
    f.extend_from_slice(&TRAILER);
    f
}

/// The data bytes of a basic frame (13 bytes): type 02, head AA, state,
/// moving distance (2), moving energy, stationary distance (2), stationary
/// energy, detection distance (2), tail 55, check 00.
pub fn basic_data(state: u8, md: u16, me: u8, sd: u16, se: u8, dd: u16) -> Vec<u8> {
    let mut d = vec![0x02, 0xAA, state];
    d.extend_from_slice(&md.to_le_bytes());
    d.push(me);
    d.extend_from_slice(&sd.to_le_bytes());
    d.push(se);
    d.extend_from_slice(&dd.to_le_bytes());
    d.extend_from_slice(&[0x55, 0x00]);
    d
}

/// A whole basic frame.
pub fn basic(state: u8, md: u16, me: u8, sd: u16, se: u8, dd: u16) -> Vec<u8> {
    frame(&basic_data(state, md, me, sd, se, dd))
}

/// The data bytes of an engineering frame: as basic, but type 01, then the
/// two maximum-gate bytes, the gate energies and the retained bytes.
pub fn engineering_data(
    state: u8,
    md: u16,
    me: u8,
    sd: u16,
    se: u8,
    dd: u16,
    max_moving: u8,
    max_stationary: u8,
    moving: &[u8],
    stationary: &[u8],
    retained: &[u8],
) -> Vec<u8> {
    let mut d = vec![0x01, 0xAA, state];
    d.extend_from_slice(&md.to_le_bytes());
    d.push(me);
    d.extend_from_slice(&sd.to_le_bytes());
    d.push(se);
    d.extend_from_slice(&dd.to_le_bytes());
    d.push(max_moving);
    d.push(max_stationary);
    d.extend_from_slice(moving);
    d.extend_from_slice(stationary);
    d.extend_from_slice(retained);
    d.extend_from_slice(&[0x55, 0x00]);
    d
}

/// A whole engineering frame with nine gates of each kind and two retained
/// bytes, like the vendor example.
pub fn engineering(state: u8, md: u16, me: u8, sd: u16, se: u8, dd: u16) -> Vec<u8> {
    frame(&engineering_data(
        state,
        md,
        me,
        sd,
        se,
        dd,
        8,
        8,
        &[1, 2, 3, 4, 5, 6, 7, 8, 9],
        &[10, 20, 30, 40, 50, 60, 70, 80, 90],
        &[0x03, 0x05],
    ))
}

/// The vendor document's basic example (v1.00): a stationary target.
///
/// ```text
/// F4 F3 F2 F1   header
/// 0D 00         length 13
/// 02 AA         data type basic, head
/// 02            target state: stationary
/// 51 00         moving distance 0x0051 = 81 cm
/// 00            moving energy 0
/// 00 00         stationary distance 0
/// 3B            stationary energy 59
/// 00 00         detection distance 0
/// 55 00         tail, check
/// F8 F7 F6 F5   trailer
/// ```
pub const VENDOR_BASIC: [u8; 23] = [
    0xF4, 0xF3, 0xF2, 0xF1, 0x0D, 0x00, 0x02, 0xAA, 0x02, 0x51, 0x00, 0x00, 0x00, 0x00, 0x3B, 0x00,
    0x00, 0x55, 0x00, 0xF8, 0xF7, 0xF6, 0xF5,
];

/// The vendor document's engineering example (v1.00).
///
/// ```text
/// F4 F3 F2 F1                      header
/// 23 00                            length 35
/// 01 AA                            data type engineering, head
/// 03                               target state: both
/// 1E 00 3C                         moving 30 cm, energy 60
/// 00 00 39                         stationary 0 cm, energy 57
/// 00 00                            detection distance 0
/// 08 08                            max gates 8 and 8
/// 3C 22 05 03 03 04 03 06 05       moving energy, gates 0 to 8
/// 00 00 39 10 13 06 06 08 04       stationary energy, gates 0 to 8
/// 03 05                            retained bytes
/// 55 00                            tail, check
/// F8 F7 F6 F5                      trailer
/// ```
pub const VENDOR_ENGINEERING: [u8; 45] = [
    0xF4, 0xF3, 0xF2, 0xF1, 0x23, 0x00, 0x01, 0xAA, 0x03, 0x1E, 0x00, 0x3C, 0x00, 0x00, 0x39, 0x00,
    0x00, 0x08, 0x08, 0x3C, 0x22, 0x05, 0x03, 0x03, 0x04, 0x03, 0x06, 0x05, 0x00, 0x00, 0x39, 0x10,
    0x13, 0x06, 0x06, 0x08, 0x04, 0x03, 0x05, 0x55, 0x00, 0xF8, 0xF7, 0xF6, 0xF5,
];
