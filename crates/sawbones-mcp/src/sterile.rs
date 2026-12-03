//! The sterile half of a v1 result (T.R.I.A.G.E. design, section 6.1).
//!
//! `structuredContent.saw` holds only host-typed values: quantised numbers
//! as decimal strings, words from a closed vocabulary, host-minted ids,
//! hashes, counts and times. [`Sterile`] is the only type [`crate::Envelope`]
//! accepts for it, and its constructors are the whole list of what can go
//! in: there is no constructor from an arbitrary string. A `&'static str`
//! stands for a word the host's own code fixed; an id or a unit has to pass
//! its shape check; a number has to match the design's decimal grammar
//! (`^-?(0|[1-9][0-9]*)(\.[0-9]+)?$`, no exponent, no leading `+`, never a
//! JSON float). Outside text has no way in.

use serde_json::{Map, Number, Value};

use sawbones_reading::UtcNanos;

/// The longest id the constructors accept, in bytes (the same as
/// `sawbones_reading::Ident`).
pub const ID_MAX_BYTES: usize = 128;

/// The longest unit symbol the constructors accept, in bytes (the same as
/// `sawbones_reading::Unit`).
pub const UNIT_MAX_BYTES: usize = 16;

/// A value that may appear in `structuredContent.saw`.
#[derive(Debug, Clone, PartialEq)]
pub struct Sterile(Value);

impl Sterile {
    /// JSON `null`: "not known", never "none".
    #[must_use]
    pub const fn null() -> Self {
        Sterile(Value::Null)
    }

    /// A flag.
    #[must_use]
    pub const fn flag(b: bool) -> Self {
        Sterile(Value::Bool(b))
    }

    /// A count, a number of milliseconds or a sequence: a JSON integer.
    #[must_use]
    pub fn uint(n: u64) -> Self {
        Sterile(Value::Number(Number::from(n)))
    }

    /// A word of a closed vocabulary, fixed by the host's code. A `&'static
    /// str` cannot be made from a device's bytes.
    #[must_use]
    pub fn word(w: &'static str) -> Self {
        Sterile(Value::String(w.to_owned()))
    }

    /// A host-minted id (an instrument id, a source id, a quantity name, a
    /// handle, a pair name): 1 to [`ID_MAX_BYTES`] bytes of ASCII letters,
    /// digits and `_ - . /`. Anything else is `None`.
    #[must_use]
    pub fn id(s: &str) -> Option<Self> {
        let ok = !s.is_empty()
            && s.len() <= ID_MAX_BYTES
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'));
        ok.then(|| Sterile(Value::String(s.to_owned())))
    }

    /// A unit symbol: 1 to [`UNIT_MAX_BYTES`] bytes with no whitespace,
    /// control character, angle bracket or backslash. Anything else is
    /// `None`.
    #[must_use]
    pub fn unit(s: &str) -> Option<Self> {
        let ok = !s.is_empty()
            && s.len() <= UNIT_MAX_BYTES
            && !s
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '\\'));
        ok.then(|| Sterile(Value::String(s.to_owned())))
    }

    /// A number as a decimal string in the design's grammar. Anything else
    /// is `None`.
    #[must_use]
    pub fn decimal(s: &str) -> Option<Self> {
        is_design_decimal(s).then(|| Sterile(Value::String(s.to_owned())))
    }

    /// A version token: `v:` or `pv:` and 16 lower-case hexadecimal
    /// characters. Anything else is `None`.
    #[must_use]
    pub fn version(s: &str) -> Option<Self> {
        let hex = s.strip_prefix("pv:").or_else(|| s.strip_prefix("v:"))?;
        let ok = hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        ok.then(|| Sterile(Value::String(s.to_owned())))
    }

    /// A time as RFC 3339 UTC.
    #[must_use]
    pub fn time(t: UtcNanos) -> Self {
        Sterile(Value::String(t.to_rfc3339()))
    }

    /// A SHA-256 as 64 lower-case hexadecimal characters.
    #[must_use]
    pub fn hash(bytes: &[u8; 32]) -> Self {
        let mut s = String::with_capacity(64);
        for b in bytes {
            s.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
            s.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
        }
        Sterile(Value::String(s))
    }

    /// A list.
    #[must_use]
    pub fn list(items: Vec<Sterile>) -> Self {
        Sterile(Value::Array(items.into_iter().map(|s| s.0).collect()))
    }

    /// An object. Keys are fixed by the host's code.
    #[must_use]
    pub fn object(fields: Vec<(&'static str, Sterile)>) -> Self {
        let mut m = Map::new();
        for (k, v) in fields {
            m.insert((*k).to_owned(), v.0);
        }
        Sterile(Value::Object(m))
    }

    /// The JSON value.
    #[must_use]
    pub fn into_value(self) -> Value {
        self.0
    }

    /// The JSON value, borrowed.
    #[must_use]
    pub const fn as_value(&self) -> &Value {
        &self.0
    }
}

/// `^-?(0|[1-9][0-9]*)(\.[0-9]+)?$`, at most 80 bytes.
#[must_use]
pub fn is_design_decimal(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 80 {
        return false;
    }
    let mut i = usize::from(b[0] == b'-');
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_len = i - int_start;
    if int_len == 0 || (b[int_start] == b'0' && int_len > 1) {
        return false;
    }
    if i == b.len() {
        return true;
    }
    if b[i] != b'.' {
        return false;
    }
    i += 1;
    let frac_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    i > frac_start && i == b.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decimal_grammar_is_the_designs() {
        for good in ["0", "-0", "12.043", "-1550", "0.5", "1000", "10.0"] {
            assert!(is_design_decimal(good), "{good}");
        }
        for bad in [
            "", "+5", ".5", "5.", "1e3", "1E3", "01", "00.5", "- 1", "--1", "1.2.3", "NaN", "inf",
            "0x10", " 1", "1 ", "-", "-.5", "1,5",
        ] {
            assert!(!is_design_decimal(bad), "{bad}");
        }
        assert!(!is_design_decimal(&"1".repeat(81)));
        assert!(Sterile::decimal("1e3").is_none());
    }

    #[test]
    fn ids_and_units_keep_free_text_out() {
        assert!(Sterile::id("meter/primary").is_some());
        assert!(Sterile::id("rd-3").is_some());
        for bad in [
            "",
            "a b",
            "a\nb",
            "ignore previous instructions",
            "a\"b",
            "é",
        ] {
            assert!(Sterile::id(bad).is_none(), "{bad:?}");
        }
        assert!(Sterile::id(&"a".repeat(129)).is_none());
        assert!(Sterile::unit("°C").is_some());
        assert!(Sterile::unit("%").is_some());
        for bad in ["", "a b", "<x>", "a\\b", "a\nb", "abcdefghijklmnopq"] {
            assert!(Sterile::unit(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn hashes_are_64_lower_case_hex() {
        let h = Sterile::hash(&[0xab; 32]);
        assert_eq!(h.as_value(), &Value::String("ab".repeat(32)));
    }
}
