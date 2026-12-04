//! The chart's bitmap font: a closed glyph set, compiled in.
//!
//! The set is the digits, the lower-case letters `a` to `z`, and `.` `-` `_`
//! `:` `/` and the space. Nothing else can be drawn: a string with any other
//! character is refused whole ([`check`]), never drawn with a stand-in or
//! with the character skipped. Labels come only from host-formatted decimals,
//! closed-vocabulary words and host-minted ids, and this is the second lock
//! on that: a word a device could shape cannot reach a pixel unless every
//! character of it is in this set.

/// Glyph width in pixels.
pub const GLYPH_W: usize = 5;
/// Glyph height in pixels.
pub const GLYPH_H: usize = 7;
/// Pixels from one glyph's left edge to the next's.
pub const ADVANCE: usize = GLYPH_W + 1;

/// A character the font has no glyph for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoGlyph;

/// Each glyph: seven rows, top first, the low five bits of a row are its
/// pixels, the leftmost pixel in bit 4.
const GLYPHS: [(char, [u8; GLYPH_H]); 42] = [
    (
        '0',
        [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
    ),
    (
        '1',
        [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
    ),
    (
        '2',
        [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
    ),
    (
        '3',
        [
            0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
        ],
    ),
    (
        '4',
        [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
    ),
    (
        '5',
        [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
    ),
    (
        '6',
        [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        '7',
        [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
    ),
    (
        '8',
        [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        '9',
        [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
    ),
    (
        'a',
        [
            0b00000, 0b00000, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111,
        ],
    ),
    (
        'b',
        [
            0b10000, 0b10000, 0b10110, 0b11001, 0b10001, 0b10001, 0b11110,
        ],
    ),
    (
        'c',
        [
            0b00000, 0b00000, 0b01110, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
    ),
    (
        'd',
        [
            0b00001, 0b00001, 0b01101, 0b10011, 0b10001, 0b10001, 0b01111,
        ],
    ),
    (
        'e',
        [
            0b00000, 0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110,
        ],
    ),
    (
        'f',
        [
            0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000,
        ],
    ),
    (
        'g',
        [
            0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110,
        ],
    ),
    (
        'h',
        [
            0b10000, 0b10000, 0b10110, 0b11001, 0b10001, 0b10001, 0b10001,
        ],
    ),
    (
        'i',
        [
            0b00100, 0b00000, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
    ),
    (
        'j',
        [
            0b00010, 0b00000, 0b00110, 0b00010, 0b00010, 0b10010, 0b01100,
        ],
    ),
    (
        'k',
        [
            0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010,
        ],
    ),
    (
        'l',
        [
            0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
    ),
    (
        'm',
        [
            0b00000, 0b00000, 0b11010, 0b10101, 0b10101, 0b10001, 0b10001,
        ],
    ),
    (
        'n',
        [
            0b00000, 0b00000, 0b10110, 0b11001, 0b10001, 0b10001, 0b10001,
        ],
    ),
    (
        'o',
        [
            0b00000, 0b00000, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
    ),
    (
        'p',
        [
            0b00000, 0b00000, 0b11110, 0b10001, 0b11110, 0b10000, 0b10000,
        ],
    ),
    (
        'q',
        [
            0b00000, 0b00000, 0b01101, 0b10011, 0b01111, 0b00001, 0b00001,
        ],
    ),
    (
        'r',
        [
            0b00000, 0b00000, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000,
        ],
    ),
    (
        's',
        [
            0b00000, 0b00000, 0b01110, 0b10000, 0b01110, 0b00001, 0b11110,
        ],
    ),
    (
        't',
        [
            0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110,
        ],
    ),
    (
        'u',
        [
            0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b10011, 0b01101,
        ],
    ),
    (
        'v',
        [
            0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
    ),
    (
        'w',
        [
            0b00000, 0b00000, 0b10001, 0b10001, 0b10101, 0b10101, 0b01010,
        ],
    ),
    (
        'x',
        [
            0b00000, 0b00000, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001,
        ],
    ),
    (
        'y',
        [
            0b00000, 0b00000, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110,
        ],
    ),
    (
        'z',
        [
            0b00000, 0b00000, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
    ),
    (
        '.',
        [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
    ),
    (
        '-',
        [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
    ),
    (
        '_',
        [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
    ),
    (
        ':',
        [
            0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000,
        ],
    ),
    (
        '/',
        [
            0b00001, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b10000,
        ],
    ),
    (' ', [0; GLYPH_H]),
];

/// The glyph for `c`, or `None` when `c` is outside the closed set.
#[must_use]
pub fn glyph(c: char) -> Option<&'static [u8; GLYPH_H]> {
    GLYPHS.iter().find(|(g, _)| *g == c).map(|(_, rows)| rows)
}

/// Whether every character of `s` is in the set.
#[must_use]
pub fn is_drawable(s: &str) -> bool {
    s.chars().all(|c| glyph(c).is_some())
}

/// Checks that `s` can be drawn whole: `Err` for the first character
/// outside the set. Nothing is substituted and nothing is skipped.
pub fn check(s: &str) -> Result<(), NoGlyph> {
    if is_drawable(s) {
        Ok(())
    } else {
        Err(NoGlyph)
    }
}

/// The width in pixels of `s`, without the space after its last glyph.
#[must_use]
pub fn text_width(s: &str) -> usize {
    let n = s.chars().count();
    if n == 0 {
        0
    } else {
        n * ADVANCE - (ADVANCE - GLYPH_W)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_set(c: char) -> bool {
        c.is_ascii_digit() || c.is_ascii_lowercase() || ".-_:/ ".contains(c)
    }

    #[test]
    fn the_set_is_exactly_the_stated_one() {
        let mut have: Vec<char> = GLYPHS.iter().map(|(c, _)| *c).collect();
        have.sort_unstable();
        have.dedup();
        assert_eq!(have.len(), 42, "no glyph is listed twice");
        for c in have {
            assert!(in_set(c), "{c:?}");
        }
        for c in ('0'..='9').chain('a'..='z').chain(".-_:/ ".chars()) {
            assert!(glyph(c).is_some(), "{c:?}");
        }
    }

    #[test]
    fn every_character_outside_the_set_is_refused() {
        // All of ASCII and the Latin-1 block, then a spread of others:
        // upper case, punctuation, controls, newline, look-alike characters.
        for code in 0u32..=0x24f {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            if in_set(c) {
                assert!(check(&c.to_string()).is_ok(), "{c:?}");
            } else {
                assert_eq!(check(&c.to_string()), Err(NoGlyph), "{c:?}");
                assert!(glyph(c).is_none(), "{c:?}");
            }
        }
        for s in [
            "A", "Z", "<", ">", "\n", "\r", "\t", "\0", "\u{b0}C", "\u{3a9}", "\u{202e}",
            "\u{200b}", "\u{ff10}", "\u{0430}", "1e3 V!", "ok\n", "x\u{301}",
        ] {
            assert_eq!(check(s), Err(NoGlyph), "{s:?}");
        }
        // One bad character anywhere refuses the whole string.
        assert_eq!(check("rd-1 ok A"), Err(NoGlyph));
        assert!(check("rd-1 dc_voltage/x:0.5-1").is_ok());
        assert!(check("").is_ok());
    }

    #[test]
    fn glyph_rows_use_five_bits_and_letters_are_not_blank() {
        for (c, rows) in GLYPHS {
            for row in rows {
                assert!(row < 32, "{c:?}");
            }
            if c != ' ' {
                assert!(rows.iter().any(|r| *r != 0), "{c:?}");
            }
        }
        assert_eq!(text_width(""), 0);
        assert_eq!(text_width("a"), 5);
        assert_eq!(text_width("ab"), 11);
    }
}
