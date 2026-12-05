//! Bytes as lowercase hexadecimal text, for link data in JSON frames.

use serde::{Deserialize, Serialize};

/// Why hexadecimal text was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HexError {
    /// An odd number of digits.
    #[error("hex text has an odd length")]
    OddLength,
    /// A character that is not `0-9` or `a-f`.
    #[error("hex text has a character outside 0-9 a-f")]
    BadDigit,
}

/// Lowercase hexadecimal text of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 0x0f)] as char);
    }
    out
}

fn nibble(c: u8) -> Result<u8, HexError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        _ => Err(HexError::BadDigit),
    }
}

/// The bytes of lowercase hexadecimal `text`. Upper case is refused, so there
/// is one spelling of every byte string.
pub fn from_hex(text: &str) -> Result<Vec<u8>, HexError> {
    let b = text.as_bytes();
    if !b.len().is_multiple_of(2) {
        return Err(HexError::OddLength);
    }
    b.chunks_exact(2)
        .map(|p| Ok((nibble(p[0])? << 4) | nibble(p[1])?))
        .collect()
}

/// Bytes that serialise as hexadecimal text.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Bytes(pub Vec<u8>);

impl TryFrom<String> for Bytes {
    type Error = HexError;
    fn try_from(s: String) -> Result<Self, HexError> {
        from_hex(&s).map(Bytes)
    }
}

impl From<Bytes> for String {
    fn from(b: Bytes) -> String {
        to_hex(&b.0)
    }
}

impl From<&[u8]> for Bytes {
    fn from(b: &[u8]) -> Self {
        Bytes(b.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_refuses_bad_text() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(from_hex(&to_hex(&all)).unwrap(), all);
        assert_eq!(from_hex("abc"), Err(HexError::OddLength));
        assert_eq!(from_hex("AB"), Err(HexError::BadDigit));
        assert_eq!(from_hex("zz"), Err(HexError::BadDigit));
        assert_eq!(from_hex("").unwrap(), Vec::<u8>::new());
    }
}
