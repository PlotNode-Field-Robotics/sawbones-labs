//! A PNG writer: indexed colour, one IDAT, written here with no crate.
//!
//! The zlib stream is one fixed-Huffman deflate block. The matcher knows two
//! distances only: 1 (a run of one pixel value) and the row stride (a row
//! like the one above it), which is what a chart with big flat areas needs.
//! The CRC-32 of each chunk and the Adler-32 of the zlib stream are computed
//! by hand below.

/// The PNG file signature.
pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Why a picture could not be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PngError {
    /// The pixels do not make a `width` by `height` picture, or a side is 0.
    Shape,
    /// The palette is empty or has more than 256 colours.
    Palette,
    /// The pixel index is not in the palette.
    Index,
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

/// CRC-32 (the PNG and zlib polynomial) of `data`.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for b in data {
        c = CRC_TABLE[((c ^ u32::from(*b)) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

/// Adler-32 of `data`.
#[must_use]
pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for byte in chunk {
            a += u32::from(*byte);
            b += a;
        }
        a %= 65_521;
        b %= 65_521;
    }
    (b << 16) | a
}

/// Writes bits least significant first, as deflate does.
struct Bits {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Bits {
    fn new() -> Self {
        Bits {
            out: Vec::new(),
            acc: 0,
            n: 0,
        }
    }

    /// `count` (at most 16) low bits of `value`, least significant first.
    fn put(&mut self, value: u32, count: u32) {
        self.acc |= value << self.n;
        self.n += count;
        while self.n >= 8 {
            self.out.push((self.acc & 0xff) as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// A Huffman code: its bits go most significant first.
    fn code(&mut self, code: u32, len: u32) {
        let mut rev = 0;
        for i in 0..len {
            rev |= ((code >> i) & 1) << (len - 1 - i);
        }
        self.put(rev, len);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push((self.acc & 0xff) as u8);
        }
        self.out
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// The longest match deflate allows.
const MAX_MATCH: usize = 258;

/// A literal or length symbol in the fixed code.
fn put_symbol(bits: &mut Bits, sym: u32) {
    match sym {
        0..=143 => bits.code(0x30 + sym, 8),
        144..=255 => bits.code(0x190 + (sym - 144), 9),
        256..=279 => bits.code(sym - 256, 7),
        _ => bits.code(0xc0 + (sym - 280), 8),
    }
}

fn put_match(bits: &mut Bits, length: usize, dist: usize) {
    // The last code whose base does not exceed the value.
    let li = LEN_BASE.iter().rposition(|b| usize::from(*b) <= length);
    let di = DIST_BASE.iter().rposition(|b| usize::from(*b) <= dist);
    let (Some(li), Some(di)) = (li, di) else {
        return;
    };
    put_symbol(bits, 257 + li as u32);
    if LEN_EXTRA[li] > 0 {
        bits.put(
            (length - usize::from(LEN_BASE[li])) as u32,
            u32::from(LEN_EXTRA[li]),
        );
    }
    bits.code(di as u32, 5);
    if DIST_EXTRA[di] > 0 {
        bits.put(
            (dist - usize::from(DIST_BASE[di])) as u32,
            u32::from(DIST_EXTRA[di]),
        );
    }
}

/// How many bytes from `at` repeat the bytes `dist` earlier (overlap allowed).
fn match_len(data: &[u8], at: usize, dist: usize) -> usize {
    if dist == 0 || dist > at {
        return 0;
    }
    let mut n = 0;
    while n < MAX_MATCH && at + n < data.len() && data[at + n] == data[at + n - dist] {
        n += 1;
    }
    n
}

/// A zlib stream of `raw`: one fixed-Huffman block, matches at distance 1
/// and at `stride`.
#[must_use]
pub fn zlib(raw: &[u8], stride: usize) -> Vec<u8> {
    let mut bits = Bits::new();
    bits.put(1, 1); // BFINAL
    bits.put(1, 2); // BTYPE 01, fixed Huffman
    let mut i = 0;
    while i < raw.len() {
        let one = match_len(raw, i, 1);
        let up = match_len(raw, i, stride);
        let (len, dist) = if up > one { (up, stride) } else { (one, 1) };
        if len >= 3 {
            put_match(&mut bits, len, dist);
            i += len;
        } else {
            put_symbol(&mut bits, u32::from(raw[i]));
            i += 1;
        }
    }
    put_symbol(&mut bits, 256);
    let body = bits.finish();
    let mut out = Vec::with_capacity(body.len() + 6);
    out.extend_from_slice(&[0x78, 0x01]);
    out.extend_from_slice(&body);
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc_input);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// An 8-bit indexed PNG: `pixels` is `width * height` palette indexes, row
/// by row, and `palette` is red, green, blue per colour.
pub fn encode(
    width: u32,
    height: u32,
    palette: &[[u8; 3]],
    pixels: &[u8],
) -> Result<Vec<u8>, PngError> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w.checked_mul(h) != Some(pixels.len()) {
        return Err(PngError::Shape);
    }
    if palette.is_empty() || palette.len() > 256 {
        return Err(PngError::Palette);
    }
    if pixels.iter().any(|p| usize::from(*p) >= palette.len()) {
        return Err(PngError::Index);
    }
    // Each row starts with its filter byte: 0, none.
    let mut raw = Vec::with_capacity(h * (w + 1));
    for row in pixels.chunks(w) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&SIGNATURE);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 3, 0, 0, 0]); // 8 bits, indexed, deflate, filter 0, no interlace
    chunk(&mut out, b"IHDR", &ihdr);
    let plte: Vec<u8> = palette.iter().flatten().copied().collect();
    chunk(&mut out, b"PLTE", &plte);
    chunk(&mut out, b"IDAT", &zlib(&raw, w + 1));
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The decoded form of a PNG this module wrote.
    pub(crate) struct Decoded {
        pub width: u32,
        pub height: u32,
        pub palette: Vec<[u8; 3]>,
        pub pixels: Vec<u8>,
    }

    struct Reader<'a> {
        data: &'a [u8],
        bit: usize,
    }

    impl Reader<'_> {
        fn bit(&mut self) -> Result<u32, String> {
            let byte = *self.data.get(self.bit / 8).ok_or("ran out of bits")?;
            let b = (byte >> (self.bit % 8)) & 1;
            self.bit += 1;
            Ok(u32::from(b))
        }

        /// `n` bits, least significant first (header and extra bits).
        fn bits(&mut self, n: u32) -> Result<u32, String> {
            let mut v = 0;
            for i in 0..n {
                v |= self.bit()? << i;
            }
            Ok(v)
        }

        /// `n` bits as a Huffman code, most significant first.
        fn code(&mut self, n: u32) -> Result<u32, String> {
            let mut v = 0;
            for _ in 0..n {
                v = (v << 1) | self.bit()?;
            }
            Ok(v)
        }

        /// One literal/length symbol of the fixed code.
        fn symbol(&mut self) -> Result<u32, String> {
            let c7 = self.code(7)?;
            if c7 <= 0b001_0111 {
                return Ok(256 + c7);
            }
            let c8 = (c7 << 1) | self.bit()?;
            if (0x30..=0xbf).contains(&c8) {
                return Ok(c8 - 0x30);
            }
            if (0xc0..=0xc7).contains(&c8) {
                return Ok(280 + c8 - 0xc0);
            }
            let c9 = (c8 << 1) | self.bit()?;
            if (0x190..=0x1ff).contains(&c9) {
                return Ok(144 + c9 - 0x190);
            }
            Err("bad code".to_owned())
        }
    }

    /// A small inflate for stored and fixed-Huffman blocks, the two kinds
    /// this crate's own PNGs may hold.
    pub(crate) fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
        let mut r = Reader { data, bit: 0 };
        let mut out: Vec<u8> = Vec::new();
        loop {
            let last = r.bits(1)?;
            match r.bits(2)? {
                0 => {
                    r.bit = r.bit.div_ceil(8) * 8;
                    let at = r.bit / 8;
                    let head = data.get(at..at + 4).ok_or("short stored header")?;
                    let len = usize::from(u16::from_le_bytes([head[0], head[1]]));
                    let nlen = u16::from_le_bytes([head[2], head[3]]);
                    if nlen != !(len as u16) {
                        return Err("stored length check".to_owned());
                    }
                    let body = data.get(at + 4..at + 4 + len).ok_or("short stored body")?;
                    out.extend_from_slice(body);
                    r.bit = (at + 4 + len) * 8;
                }
                1 => loop {
                    let sym = r.symbol()?;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let li = (sym - 257) as usize;
                        let base = *LEN_BASE.get(li).ok_or("bad length symbol")?;
                        let len = usize::from(base) + r.bits(u32::from(LEN_EXTRA[li]))? as usize;
                        let di = r.code(5)? as usize;
                        let dbase = *DIST_BASE.get(di).ok_or("bad distance symbol")?;
                        let dist = usize::from(dbase) + r.bits(u32::from(DIST_EXTRA[di]))? as usize;
                        if dist > out.len() {
                            return Err("distance too far back".to_owned());
                        }
                        for _ in 0..len {
                            out.push(out[out.len() - dist]);
                        }
                    }
                },
                _ => return Err("block type not stored or fixed".to_owned()),
            }
            if last == 1 {
                return Ok(out);
            }
        }
    }

    /// Checks the signature, every chunk's CRC, the zlib header and Adler-32,
    /// and returns the picture.
    pub(crate) fn decode(png: &[u8]) -> Result<Decoded, String> {
        if png.get(..8) != Some(&SIGNATURE[..]) {
            return Err("signature".to_owned());
        }
        let mut at = 8;
        let mut kinds: Vec<[u8; 4]> = Vec::new();
        let (mut ihdr, mut plte, mut idat) = (Vec::new(), Vec::new(), Vec::new());
        while at < png.len() {
            let head = png.get(at..at + 8).ok_or("short chunk head")?;
            let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
            let kind = [head[4], head[5], head[6], head[7]];
            let body = png.get(at + 8..at + 8 + len).ok_or("short chunk body")?;
            let crc = png.get(at + 8 + len..at + 12 + len).ok_or("short crc")?;
            let crc = u32::from_be_bytes([crc[0], crc[1], crc[2], crc[3]]);
            if crc != crc32(&png[at + 4..at + 8 + len]) {
                return Err(format!("crc of {kind:?}"));
            }
            match &kind {
                b"IHDR" => ihdr = body.to_vec(),
                b"PLTE" => plte = body.to_vec(),
                b"IDAT" => idat.extend_from_slice(body),
                _ => {}
            }
            kinds.push(kind);
            at += 12 + len;
        }
        if at != png.len() {
            return Err("trailing bytes".to_owned());
        }
        if kinds != [*b"IHDR", *b"PLTE", *b"IDAT", *b"IEND"] {
            return Err(format!("chunk order {kinds:?}"));
        }
        if ihdr.len() != 13 || ihdr[8..] != [8, 3, 0, 0, 0] {
            return Err("IHDR".to_owned());
        }
        let width = u32::from_be_bytes([ihdr[0], ihdr[1], ihdr[2], ihdr[3]]);
        let height = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]);
        if idat.len() < 6
            || idat[0] != 0x78
            || (u32::from(idat[0]) * 256 + u32::from(idat[1])) % 31 != 0
        {
            return Err("zlib header".to_owned());
        }
        let adler_at = idat.len() - 4;
        let raw = inflate(&idat[2..adler_at])?;
        let adler = u32::from_be_bytes([
            idat[adler_at],
            idat[adler_at + 1],
            idat[adler_at + 2],
            idat[adler_at + 3],
        ]);
        if adler != adler32(&raw) {
            return Err("adler32".to_owned());
        }
        let (w, h) = (width as usize, height as usize);
        if raw.len() != h * (w + 1) {
            return Err("raw length".to_owned());
        }
        let mut pixels = Vec::with_capacity(w * h);
        for row in raw.chunks(w + 1) {
            if row[0] != 0 {
                return Err("filter".to_owned());
            }
            pixels.extend_from_slice(&row[1..]);
        }
        Ok(Decoded {
            width,
            height,
            palette: plte.chunks(3).map(|c| [c[0], c[1], c[2]]).collect(),
            pixels,
        })
    }

    #[test]
    fn crc32_and_adler32_match_the_known_values() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
        assert_eq!(adler32(b""), 1);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        let big = vec![0xffu8; 100_000];
        // Cross-check the block-wise reduction against the plain definition.
        let (mut a, mut b) = (1u64, 0u64);
        for x in &big {
            a = (a + u64::from(*x)) % 65_521;
            b = (b + a) % 65_521;
        }
        assert_eq!(u64::from(adler32(&big)), (b << 16) | a);
    }

    #[test]
    fn a_small_picture_decodes_to_the_same_pixels() {
        let palette = [[255, 255, 255], [0, 0, 0], [200, 30, 30]];
        let (w, h) = (37usize, 11usize);
        let pixels: Vec<u8> = (0..w * h)
            .map(|i| {
                if (i / 5) % 3 == 0 {
                    2
                } else {
                    u8::from(i % 7 == 0)
                }
            })
            .collect();
        let png = encode(w as u32, h as u32, &palette, &pixels).unwrap();
        let d = decode(&png).unwrap();
        assert_eq!((d.width, d.height), (w as u32, h as u32));
        assert_eq!(d.palette, palette);
        assert_eq!(d.pixels, pixels);
    }

    #[test]
    fn long_runs_and_repeated_rows_round_trip_and_compress() {
        let palette = [[255, 255, 255], [0, 0, 0]];
        let (w, h) = (640usize, 360usize);
        let mut pixels = vec![0u8; w * h];
        for y in 0..h {
            pixels[y * w + 10] = 1;
        }
        let png = encode(w as u32, h as u32, &palette, &pixels).unwrap();
        assert!(png.len() < 8 * 1024, "{}", png.len());
        assert_eq!(decode(&png).unwrap().pixels, pixels);
    }

    #[test]
    fn matches_of_every_length_and_distance_round_trip() {
        // A sweep over run lengths around the code boundaries, with the
        // stride matcher seeing rows of different widths.
        for width in [1usize, 2, 3, 7, 40, 300, 700] {
            let palette = [[0, 0, 0], [9, 9, 9], [18, 18, 18]];
            let h = 9;
            let pixels: Vec<u8> = (0..width * h)
                .map(|i| u8::from((i / (1 + i % 11)) % 3 == 0) + u8::from(i % 97 == 0))
                .collect();
            let png = encode(width as u32, h as u32, &palette, &pixels).unwrap();
            assert_eq!(decode(&png).unwrap().pixels, pixels, "width {width}");
        }
    }

    #[test]
    fn the_test_inflate_reads_stored_blocks_too() {
        let mut stream = vec![0b0000_0000u8]; // not final, stored
        stream.extend_from_slice(&[3, 0, 0xfc, 0xff, 1, 2, 3]);
        stream.push(0b0000_0001); // final, stored
        stream.extend_from_slice(&[2, 0, 0xfd, 0xff, 4, 5]);
        assert_eq!(inflate(&stream).unwrap(), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_damaged_chunk_is_caught_by_the_decoder() {
        let png = encode(2, 2, &[[0, 0, 0], [1, 1, 1]], &[0, 1, 1, 0]).unwrap();
        let mut bad = png.clone();
        let last = bad.len() - 20;
        bad[last] ^= 1;
        assert!(decode(&bad).is_err());
        let mut bad = png;
        bad[0] = 0;
        assert!(decode(&bad).is_err());
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        assert_eq!(encode(0, 1, &[[0; 3]], &[]), Err(PngError::Shape));
        assert_eq!(encode(2, 2, &[[0; 3]], &[0, 0, 0]), Err(PngError::Shape));
        assert_eq!(encode(1, 1, &[], &[0]), Err(PngError::Palette));
        assert_eq!(encode(1, 1, &[[0; 3]], &[1]), Err(PngError::Index));
    }
}
