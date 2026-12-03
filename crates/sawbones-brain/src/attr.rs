//! Small helpers for reading and parsing one attribute file.
//!
//! A reader parses the raw bytes first and keeps the raw text only as
//! [`WorldText`] (in provenance and in errors). Nothing here puts file
//! contents into an error message.

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{InstrumentError, RAW_TEXT_MAX_BYTES};
use sawbones_reading::WorldText;

/// The raw bytes of one attribute file.
pub(crate) struct Attr {
    pub(crate) raw: Vec<u8>,
}

impl Attr {
    /// Reads `attr` from `dir`, at most `ATTR_MAX_BYTES` bytes.
    pub(crate) fn read(dir: &SysfsDir, attr: &str) -> Result<Self, InstrumentError> {
        Ok(Self {
            raw: dir.read_bytes(attr)?,
        })
    }

    pub(crate) fn malformed(&self) -> InstrumentError {
        InstrumentError::Malformed(WorldText::from_bytes_lossy(&self.raw, RAW_TEXT_MAX_BYTES))
    }

    /// The content as UTF-8 text without surrounding whitespace.
    pub(crate) fn text(&self) -> Result<&str, InstrumentError> {
        std::str::from_utf8(&self.raw)
            .map(str::trim)
            .map_err(|_| self.malformed())
    }

    /// The content as a plain base-10 integer: optional leading `-`, then
    /// ASCII digits only (no `+`, no spaces inside, no hex).
    pub(crate) fn int(&self) -> Result<i64, InstrumentError> {
        let text = self.text()?;
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(self.malformed());
        }
        text.parse().map_err(|_| self.malformed())
    }

    /// The content as an integer in `lo..=hi`.
    pub(crate) fn int_in(&self, lo: i64, hi: i64) -> Result<i64, InstrumentError> {
        let v = self.int()?;
        if (lo..=hi).contains(&v) {
            Ok(v)
        } else {
            Err(self.malformed())
        }
    }
}

/// Exact decimal text for a value held in thousandths, by integer
/// arithmetic only: `48312` is `"48.312"`, `-500` is `"-0.500"`.
pub(crate) fn thousandths_to_decimal(milli: i64) -> String {
    let sign = if milli < 0 { "-" } else { "" };
    let abs = milli.unsigned_abs();
    format!("{sign}{}.{:03}", abs / 1000, abs % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(bytes: &[u8]) -> Attr {
        Attr {
            raw: bytes.to_vec(),
        }
    }

    #[test]
    fn thousandths_are_exact_and_keep_the_sign() {
        assert_eq!(thousandths_to_decimal(48312), "48.312");
        assert_eq!(thousandths_to_decimal(0), "0.000");
        assert_eq!(thousandths_to_decimal(5), "0.005");
        assert_eq!(thousandths_to_decimal(-500), "-0.500");
        assert_eq!(thousandths_to_decimal(-1), "-0.001");
        assert_eq!(thousandths_to_decimal(1000), "1.000");
        assert_eq!(thousandths_to_decimal(i64::MIN), "-9223372036854775.808");
    }

    #[test]
    fn integers_are_strict() {
        assert_eq!(attr(b"42\n").int().unwrap(), 42);
        assert_eq!(attr(b"-7").int().unwrap(), -7);
        for bad in [
            &b""[..],
            b"\n",
            b"+5",
            b"0x10",
            b"4 2",
            b"4.2",
            b"-",
            b"--1",
            b"1e3",
            b"99999999999999999999",
            b"\xff\xfe",
        ] {
            assert!(
                matches!(attr(bad).int(), Err(InstrumentError::Malformed(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn range_is_inclusive_at_both_ends() {
        assert_eq!(attr(b"0").int_in(0, 255).unwrap(), 0);
        assert_eq!(attr(b"255").int_in(0, 255).unwrap(), 255);
        assert!(attr(b"256").int_in(0, 255).is_err());
        assert!(attr(b"-1").int_in(0, 255).is_err());
    }
}
