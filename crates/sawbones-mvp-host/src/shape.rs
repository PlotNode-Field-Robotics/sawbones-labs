//! What the v1 result shape needs besides the envelope (T.R.I.A.G.E. design,
//! sections 6.3 and 6.4): how a number is written, the content hash that
//! stamps a stored set of readings, and the version tokens.
//!
//! ## Numbers
//!
//! [`format_decimal`] turns what an instrument sent (`+5`, `.5`, `1e3`,
//! `12.0430000000000001`) into the design's grammar
//! (`^-?(0|[1-9][0-9]*)(\.[0-9]+)?$`): no exponent, no leading `+`, rounded
//! to at most [`MAX_SIGNIFICANT_DIGITS`] significant digits (half away from
//! zero), so a device cannot choose how many digits reach the agent. The
//! instrument's enrolled resolution is not in the configuration yet, so
//! only the compiled cap applies. Trailing zeros the instrument sent are
//! kept: `53.20` and `53.2` say different things about resolution.
//!
//! ## Versions
//!
//! A version token is `v:` (a complete read) or `pv:` (a projected or cut
//! read) and 16 hexadecimal characters, a hash of the subject's name, the
//! boot epoch, a *generation* and the content. The generation rises each
//! time the subject's content differs from what was last seen, so a token
//! never comes back after A, B, A. The ledger that counts generations is the
//! [`VersionLedger`] seam: [`MemoryLedger`] keeps them in memory (they start
//! again at a restart, which is why the epoch is hashed in: a token from
//! before a restart never equals one made after it), and a persistent store
//! can implement the trait later without any tool changing.

use std::collections::BTreeMap;

use sha2::{Digest as _, Sha256};

use sawbones_instrument::vocab::{quantity, unit};
use sawbones_mcp::sterile::Vocabulary;
use sawbones_reading::{Reading, UtcNanos};

use crate::host::Host;

/// The most significant digits a number may have when it reaches the agent.
/// The lead's reading: the design asks for "a compiled cap" and names none.
pub const MAX_SIGNIFICANT_DIGITS: usize = 12;

/// The most places a plain-decimal rendering may shift the point by (an
/// exponent beyond this is not written out; the value is `None`).
const MAX_SHIFT: i64 = 40;

/// Tag of the content hash of a stored set of readings.
pub const EVIDENCE_TAG: &[u8] = b"saw/evidence/rd/1";
/// Tag of the digest of a subject's content, before versioning.
pub const CONTENT_TAG: &[u8] = b"saw/version-content/1";
/// Tag of a version token.
pub const VERSION_TAG: &[u8] = b"saw/version/1";

/// `text` (a `DecimalValue`: optional sign, digits with an optional point,
/// optional exponent) in the design's grammar, or `None` when it cannot be
/// written as a plain decimal within bounds.
#[must_use]
pub fn format_decimal(text: &str) -> Option<String> {
    format_decimal_marked(text).map(|(d, _)| d)
}

/// [`format_decimal`], and whether rounding dropped a nonzero digit: the
/// value is then not exactly what the instrument sent, and the result says
/// so (`rounded` in the structured half, a note in the text), so that zeros
/// the cap wrote are never read as digits the instrument sent.
#[must_use]
pub fn format_decimal_marked(text: &str) -> Option<(String, bool)> {
    let mut rounded = false;
    let b = text.as_bytes();
    let mut i = 0;
    let negative = match b.first() {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut int = String::new();
    while i < b.len() && b[i].is_ascii_digit() {
        int.push(char::from(b[i]));
        i += 1;
    }
    let mut frac = String::new();
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            frac.push(char::from(b[i]));
            i += 1;
        }
    }
    if int.is_empty() && frac.is_empty() {
        return None;
    }
    let mut exp: i64 = 0;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        let neg = match b.get(i) {
            Some(b'-') => {
                i += 1;
                true
            }
            Some(b'+') => {
                i += 1;
                false
            }
            _ => false,
        };
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            exp = exp.checked_mul(10)?.checked_add(i64::from(b[i] - b'0'))?;
            if exp > 100_000 {
                return None;
            }
            i += 1;
        }
        if i == start {
            return None;
        }
        if neg {
            exp = -exp;
        }
    }
    if i != b.len() {
        return None;
    }
    // value = 0.DIGITS x 10^point
    let mut digits = format!("{int}{frac}");
    let mut point = i64::try_from(int.len()).ok()?.checked_add(exp)?;
    let lead = digits.len() - digits.trim_start_matches('0').len();
    digits.drain(..lead);
    point -= i64::try_from(lead).ok()?;
    if digits.is_empty() {
        // Zero keeps the places the instrument sent (`0.000000`), up to the
        // digit cap; the sign of a zero is dropped.
        let places = if exp == 0 {
            frac.len().min(MAX_SIGNIFICANT_DIGITS)
        } else {
            0
        };
        return Some((
            if places == 0 {
                "0".to_owned()
            } else {
                format!("0.{}", "0".repeat(places))
            },
            false,
        ));
    }
    if digits.len() > MAX_SIGNIFICANT_DIGITS {
        let round_up = digits.as_bytes()[MAX_SIGNIFICANT_DIGITS] >= b'5';
        rounded = digits.as_bytes()[MAX_SIGNIFICANT_DIGITS..]
            .iter()
            .any(|d| *d != b'0');
        digits.truncate(MAX_SIGNIFICANT_DIGITS);
        if round_up {
            let mut bytes = digits.into_bytes();
            let mut k = bytes.len();
            loop {
                if k == 0 {
                    bytes.insert(0, b'1');
                    bytes.truncate(MAX_SIGNIFICANT_DIGITS);
                    point += 1;
                    break;
                }
                k -= 1;
                if bytes[k] == b'9' {
                    bytes[k] = b'0';
                } else {
                    bytes[k] += 1;
                    break;
                }
            }
            digits = String::from_utf8(bytes).ok()?;
        }
    }
    let len = i64::try_from(digits.len()).ok()?;
    if point > len + MAX_SHIFT || point < -MAX_SHIFT {
        return None;
    }
    let body = if point <= 0 {
        let zeros = usize::try_from(-point).ok()?;
        format!("0.{}{digits}", "0".repeat(zeros))
    } else if point >= len {
        let zeros = usize::try_from(point - len).ok()?;
        format!("{digits}{}", "0".repeat(zeros))
    } else {
        let at = usize::try_from(point).ok()?;
        format!("{}.{}", &digits[..at], &digits[at..])
    };
    Some((if negative { format!("-{body}") } else { body }, rounded))
}

/// The unit spellings a result may carry: the compiled vocabulary's, and
/// nothing else. Two of them (`\u{b0}C`, `\u{3a9}`) are not ASCII; they are
/// literal table items, and no other non-ASCII string can pass. The output
/// schemas list exactly these.
pub const UNITS: [&str; 16] = [
    unit::VOLT,
    unit::AMPERE,
    unit::WATT,
    unit::OHM,
    unit::FARAD,
    unit::HERTZ,
    unit::SECOND,
    unit::MILLISECOND,
    unit::CELSIUS,
    unit::PERCENT,
    unit::METRE,
    unit::METRE_PER_SECOND_SQUARED,
    unit::RPM,
    unit::BIT_PER_SECOND,
    unit::MEGABIT_PER_SECOND,
    unit::DBM,
];

/// The quantity names a result may carry: the compiled vocabulary's.
pub const QUANTITIES: [&str; 22] = [
    quantity::VOLT_DC,
    quantity::VOLT_AC,
    quantity::CURR_DC,
    quantity::CURR_AC,
    quantity::RES,
    quantity::CAP,
    quantity::FREQ,
    quantity::PERIOD,
    quantity::TEMP,
    quantity::HUMIDITY_RELATIVE,
    quantity::POWER,
    quantity::DISTANCE,
    quantity::ACCEL,
    quantity::SPEED_ROTATIONAL,
    quantity::FLAG,
    quantity::COUNT,
    quantity::LEVEL,
    quantity::LINK_SPEED,
    quantity::THROUGHPUT,
    quantity::JITTER,
    quantity::LOSS,
    quantity::SIGNAL_STRENGTH,
];

/// The channel names the compiled readers serve, other than the network
/// counters ([`crate::readers::NET_CHANNELS`]). `tests/shape.rs` checks that
/// every channel of every simulated instrument is covered.
pub const CHANNELS: [&str; 55] = [
    "soc",
    "fan",
    "fan_pwm",
    "fan_fault",
    "fan_present",
    "rtc_present",
    "primary",
    "secondary",
    "vbus",
    "ibus",
    "cc1",
    "cc2",
    "d_plus",
    "d_minus",
    "internal_supply",
    "temperature",
    "tip",
    "setpoint",
    "handle",
    "input",
    "heater",
    "tip_resistance",
    "power_level",
    "mode",
    "temp",
    "humidity_relative",
    "probe",
    "x",
    "y",
    "z",
    "presence",
    "moving",
    "stationary",
    "moving_distance",
    "stationary_distance",
    "detection_distance",
    "moving_energy",
    "stationary_energy",
    "bytes",
    "chunks",
    "frames_crc_ok",
    "quiet_reads",
    "unframed_runs",
    "file_bytes",
    "last_byte_unix_s",
    "capturing",
    "counters_dropped",
    "undervoltage_now",
    "freq_capped_now",
    "throttled_now",
    "soft_temp_limit_now",
    "undervoltage_occurred",
    "freq_capped_occurred",
    "throttled_occurred",
    "soft_temp_limit_occurred",
];

/// The subjects of versions that are not instruments.
pub const SUBJECTS: [&str; 8] = [
    "bench",
    "crosscheck",
    "energy",
    "joints",
    "inventory",
    "usb",
    "session",
    "explain",
];

/// Every vocabulary a result may draw ids from. Built at start from compiled
/// tables and the operator's configuration, so a device cannot add to it.
#[derive(Debug, Clone)]
pub struct Vocab {
    /// Instrument ids, pair names, principals and version subjects.
    pub names: Vocabulary,
    /// Channel names.
    pub channels: Vocabulary,
    /// Quantity names.
    pub quantities: Vocabulary,
    /// Unit spellings.
    pub units: Vocabulary,
}

impl Vocab {
    /// The vocabularies for `host`: the compiled tables, and the ids and pair
    /// names of the operator's file.
    #[must_use]
    pub fn for_host(host: &Host) -> Self {
        let mut names = Vocabulary::fixed(&SUBJECTS);
        for s in host.slots() {
            names.add_operator_name(s.config().id.as_str());
            names.add_operator_name(&format!("instrument/{}", s.config().id));
        }
        for p in host.pairs() {
            names.add_operator_name(p.config().name.as_str());
        }
        let mut channels = Vocabulary::fixed(&CHANNELS);
        channels.add_fixed(&crate::readers::NET_CHANNELS);
        Vocab {
            names,
            channels,
            quantities: Vocabulary::fixed(&QUANTITIES),
            units: Vocabulary::fixed(&UNITS),
        }
    }
}

/// A SHA-256 as 64 lower-case hexadecimal characters.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        s.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    s
}

fn put(h: &mut Sha256, bytes: &[u8]) {
    // A length prefix, so two different splits never hash alike.
    h.update(u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    h.update(bytes);
}

/// The content hash of a stored set of readings (`rd-N`): SHA-256 of the tag
/// `saw/evidence/rd/1`, then for each channel, in order, its source id and
/// each reading's canonical JSON (`Reading::canonical_json`, the one form
/// anything that hashes a reading uses), each length-prefixed. Anyone holding
/// the same readings can recompute it. It says which records are meant; it
/// does not make them trusted.
#[must_use]
pub fn evidence_hash(channels: &[(String, Vec<Reading>)]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(EVIDENCE_TAG);
    for (source, readings) in channels {
        put(&mut h, source.as_bytes());
        h.update(
            u64::try_from(readings.len())
                .unwrap_or(u64::MAX)
                .to_be_bytes(),
        );
        for r in readings {
            put(&mut h, r.canonical_json().as_bytes());
        }
    }
    h.finalize().into()
}

/// The digest of a subject's content (its stable typed form, as JSON).
#[must_use]
pub fn content_digest(canonical: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(CONTENT_TAG);
    h.update(canonical);
    h.finalize().into()
}

/// What counts generations of each subject's content. **The seam for the
/// persistent store**: a store that remembers generations across restarts
/// implements this and replaces [`MemoryLedger`] with
/// `Bench::set_version_ledger`; no tool changes.
///
/// Only the host's own observation moves a generation ([`observe`]); a read
/// only looks up ([`current`]) and records nothing, so what one principal
/// reads can never change a token another principal sees (#380).
///
/// [`observe`]: VersionLedger::observe
/// [`current`]: VersionLedger::current
pub trait VersionLedger: Send {
    /// The host saw `digest` as the content of `subject` at a tick. The
    /// generation moves (1 the first time) when the digest is not the one
    /// last observed, and never goes back to one it has used.
    fn observe(&mut self, subject: &str, digest: &[u8; 32]);

    /// The generation a read of `subject` with `digest` uses, recording
    /// nothing: the last observed generation when `digest` is the one last
    /// observed, one more when it is not (the content changed since the last
    /// tick; the next observation of it will count the same generation), and
    /// 0 for a subject never observed.
    fn current(&self, subject: &str, digest: &[u8; 32]) -> u64;

    /// A value that differs between runs of the host, hashed into every
    /// token so tokens never repeat across a restart that resets the count.
    fn epoch(&self) -> i64;
}

/// A version epoch that differs between runs of the host: the system clock
/// and the process id. The simulated bench's own clock always starts at the
/// same instant, so it cannot seed one. The daemon does not trust this (a
/// Pi with no clock battery can repeat it): it uses a persisted boot counter
/// (`crate::epoch`).
#[must_use]
pub fn process_epoch() -> UtcNanos {
    let now = UtcNanos::now().nanos_since(UtcNanos::from_unix_nanos(0));
    UtcNanos::from_unix_nanos(now.wrapping_add(i64::from(std::process::id())))
}

/// Generations in memory. They start again when the host does.
#[derive(Debug)]
pub struct MemoryLedger {
    epoch: i64,
    seen: BTreeMap<String, ([u8; 32], u64)>,
}

impl MemoryLedger {
    /// A ledger whose epoch is `start`, the host clock's time at its start.
    #[must_use]
    pub fn new(start: UtcNanos) -> Self {
        MemoryLedger::with_epoch(start.nanos_since(UtcNanos::from_unix_nanos(0)))
    }

    /// A ledger with this epoch.
    #[must_use]
    pub fn with_epoch(epoch: i64) -> Self {
        MemoryLedger {
            epoch,
            seen: BTreeMap::new(),
        }
    }

    /// The generation last observed for `subject`, if any (for tests).
    #[must_use]
    pub fn observed(&self, subject: &str) -> Option<u64> {
        self.seen.get(subject).map(|(_, g)| *g)
    }

    /// How many subjects have been observed (for tests).
    #[must_use]
    pub fn subjects(&self) -> usize {
        self.seen.len()
    }
}

impl VersionLedger for MemoryLedger {
    fn observe(&mut self, subject: &str, digest: &[u8; 32]) {
        match self.seen.get_mut(subject) {
            Some((last, generation)) => {
                if last != digest {
                    *last = *digest;
                    *generation = generation.saturating_add(1);
                }
            }
            None => {
                self.seen.insert(subject.to_owned(), (*digest, 1));
            }
        }
    }

    fn current(&self, subject: &str, digest: &[u8; 32]) -> u64 {
        match self.seen.get(subject) {
            Some((last, generation)) if last == digest => *generation,
            Some((_, generation)) => generation.saturating_add(1),
            None => 0,
        }
    }

    fn epoch(&self) -> i64 {
        self.epoch
    }
}

/// A version token for `subject` at `generation` with `digest`.
/// `complete` is true for a complete read (`v:`), false for a projected or
/// cut one (`pv:`).
#[must_use]
pub fn token(
    epoch: i64,
    subject: &str,
    generation: u64,
    digest: &[u8; 32],
    complete: bool,
) -> String {
    let mut h = Sha256::new();
    h.update(VERSION_TAG);
    h.update(epoch.to_be_bytes());
    put(&mut h, subject.as_bytes());
    h.update(generation.to_be_bytes());
    h.update(digest);
    h.update([u8::from(complete)]);
    let out: [u8; 32] = h.finalize().into();
    format!("{}{}", if complete { "v:" } else { "pv:" }, hex(&out[..8]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_mcp::sterile::is_design_decimal;

    #[test]
    fn numbers_are_written_in_the_designs_grammar() {
        for (input, want) in [
            ("12.043", "12.043"),
            ("+5", "5"),
            (".5", "0.5"),
            ("5.", "5"),
            ("-0", "0"),
            ("0.000", "0.000"),
            ("-0.50", "-0.50"),
            ("0e5", "0"),
            ("007", "7"),
            ("1e3", "1000"),
            ("1.5E-3", "0.0015"),
            ("-2.50e1", "-25.0"),
            ("53.20", "53.20"),
            ("100", "100"),
            ("0.1", "0.1"),
        ] {
            assert_eq!(format_decimal(input).as_deref(), Some(want), "{input}");
        }
    }

    #[test]
    fn digits_are_capped_and_rounded_half_away_from_zero() {
        assert_eq!(
            format_decimal("12.0430000000000001").as_deref(),
            Some("12.0430000000")
        );
        assert_eq!(
            format_decimal("3.1415926535897932").as_deref(),
            Some("3.14159265359")
        );
        assert_eq!(
            format_decimal("-3.1415926535897932").as_deref(),
            Some("-3.14159265359")
        );
        assert_eq!(
            format_decimal("999999999999.9").as_deref(),
            Some("1000000000000")
        );
        assert_eq!(
            format_decimal("0.99999999999999").as_deref(),
            Some("1.00000000000")
        );
    }

    #[test]
    fn rounding_that_drops_a_nonzero_digit_is_marked() {
        let m = |t: &str| format_decimal_marked(t).unwrap();
        assert_eq!(m("1234567890129"), ("1234567890130".to_owned(), true));
        assert_eq!(
            m("12345678901234567890"),
            ("12345678901200000000".to_owned(), true)
        );
        assert_eq!(m("12.000000000000400"), ("12.0000000000".to_owned(), true));
        // Dropping only zeros loses nothing, so it is not marked.
        assert_eq!(m("12.00000000000000"), ("12.0000000000".to_owned(), false));
        assert_eq!(m("5.0123"), ("5.0123".to_owned(), false));
        assert_eq!(m("1e3"), ("1000".to_owned(), false));
    }

    #[test]
    fn what_cannot_be_written_plainly_is_refused() {
        for bad in [
            "", "-", "e5", "1e", "1e999999", "1e50", "1e-50", "abc", "1.2.3", "1 ",
        ] {
            assert!(format_decimal(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn every_output_is_in_the_grammar() {
        for input in [
            "0",
            "1",
            "-1",
            "+1",
            ".1",
            "1.",
            "1e1",
            "1e-1",
            "123456789012345678",
            "0.000001234",
            "9e9",
            "-9.99999999999999e5",
        ] {
            let out = format_decimal(input).unwrap();
            assert!(is_design_decimal(&out), "{input} -> {out}");
        }
    }

    /// Units and names a result may carry hold no control, format, bidi or
    /// zero-width character, no space, and the only non-ASCII items are the
    /// two unit symbols the compiled vocabulary has.
    #[test]
    fn the_tables_hold_no_invisible_or_free_text_characters() {
        let bad = |c: char| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c as u32, 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0xfeff | 0xad)
        };
        for table in [
            &UNITS[..],
            &QUANTITIES[..],
            &CHANNELS[..],
            &SUBJECTS[..],
            &crate::readers::NET_CHANNELS[..],
        ] {
            for item in table {
                assert!(!item.is_empty() && item.len() <= 32, "{item:?}");
                assert!(!item.chars().any(bad), "{item:?}");
            }
        }
        for item in QUANTITIES
            .iter()
            .chain(CHANNELS.iter())
            .chain(SUBJECTS.iter())
        {
            assert!(item.is_ascii(), "{item:?}");
        }
        let non_ascii: Vec<&str> = UNITS.iter().copied().filter(|u| !u.is_ascii()).collect();
        assert_eq!(non_ascii, ["\u{3a9}", "\u{b0}C"]);
    }

    #[test]
    fn a_token_never_comes_back_after_a_b_a() {
        let mut ledger = MemoryLedger::new(UtcNanos::from_unix_nanos(5));
        let a = content_digest(b"A");
        let b = content_digest(b"B");
        let mut seen = Vec::new();
        for d in [&a, &b, &a, &a, &b] {
            ledger.observe("instrument/x", d);
            let g = ledger.current("instrument/x", d);
            seen.push((g, token(ledger.epoch(), "instrument/x", g, d, true)));
        }
        assert_eq!(seen[2].0, 3);
        // Unchanged content keeps its token.
        assert_eq!(seen[2].1, seen[3].1);
        // A, B, A: three different tokens.
        assert_ne!(seen[0].1, seen[1].1);
        assert_ne!(seen[0].1, seen[2].1);
        assert_ne!(seen[1].1, seen[2].1);
        assert_ne!(seen[3].1, seen[4].1);
    }

    /// #380: the generation moves when the host observes a change, not when
    /// someone reads, so A, B, A with no read during B gives a new token.
    #[test]
    fn regression_380_a_token_never_comes_back_after_a_b_a_without_a_read() {
        let mut ledger = MemoryLedger::new(UtcNanos::from_unix_nanos(5));
        let a = content_digest(b"A");
        let b = content_digest(b"B");
        ledger.observe("usb", &a);
        let first = token(ledger.epoch(), "usb", ledger.current("usb", &a), &a, true);
        // Reads record nothing: any number leave the ledger as it was.
        for _ in 0..10 {
            assert_eq!(ledger.current("usb", &a), 1);
            assert_eq!(ledger.current("usb", &b), 2);
        }
        assert_eq!(ledger.observed("usb"), Some(1));
        // B and A are observed with no read between.
        ledger.observe("usb", &b);
        ledger.observe("usb", &a);
        let again = token(ledger.epoch(), "usb", ledger.current("usb", &a), &a, true);
        assert_ne!(first, again);
        // A subject never observed has generation 0, and a read of it
        // records nothing.
        assert_eq!(ledger.current("never", &a), 0);
        assert_eq!(ledger.subjects(), 1);
        // A read of changed content uses the generation the next tick will.
        let ahead = ledger.current("usb", &b);
        ledger.observe("usb", &b);
        assert_eq!(ahead, ledger.current("usb", &b));
    }

    #[test]
    fn a_token_differs_across_subjects_epochs_and_completeness() {
        let d = content_digest(b"A");
        let t = token(1, "a", 1, &d, true);
        assert_ne!(t, token(1, "b", 1, &d, true));
        assert_ne!(t, token(2, "a", 1, &d, true));
        assert!(t.starts_with("v:") && t.len() == 2 + 16);
        let p = token(1, "a", 1, &d, false);
        assert!(p.starts_with("pv:") && p.len() == 3 + 16);
        assert_ne!(&t[2..], &p[3..]);
    }
}
