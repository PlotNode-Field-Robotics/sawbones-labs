//! Charts the bench draws itself (T.R.I.A.G.E. design, section 7.5).
//!
//! A chart is built from numbers the host computed and labels from a closed
//! glyph set ([`font`]), rasterised into an indexed picture and written as a
//! PNG by [`png`], with no crate. Nothing a device said can reach a pixel
//! except as a number the host drew: the only way to put text on the picture
//! is [`Canvas::text`], which refuses any character outside the font.

pub mod font;
pub mod png;

use font::{NoGlyph, ADVANCE, GLYPH_H, GLYPH_W};

/// Picture width in pixels.
pub const WIDTH: usize = 640;
/// Picture height in pixels.
pub const HEIGHT: usize = 360;
/// The most bytes a chart's PNG may be. The largest allowed chart (64
/// buckets, 4 series) is far under it; a picture over it is refused.
pub const PNG_CAP_BYTES: usize = 64 * 1024;
/// The most buckets a series is drawn in.
pub const MAX_BUCKETS: usize = 64;
/// The most series in one chart.
pub const MAX_SERIES: usize = 4;
/// The widest series label, in glyphs.
pub const MAX_SERIES_LABEL: usize = 24;
/// The widest y-axis label, in glyphs.
pub const MAX_Y_LABEL: usize = 13;

const WHITE: u8 = 0;
const BLACK: u8 = 1;
const GREY: u8 = 2;
/// The first series colour; series `i` is `FIRST_SERIES + i`.
const FIRST_SERIES: u8 = 3;

/// White, black, light grey, then one colour per series (blue, orange,
/// green, vermillion: distinguishable by people with common colour-vision
/// differences).
const PALETTE: [[u8; 3]; 7] = [
    [255, 255, 255],
    [0, 0, 0],
    [215, 215, 215],
    [0, 114, 178],
    [230, 159, 0],
    [0, 158, 115],
    [213, 94, 0],
];

/// The closed word for each series colour, for the text legend.
pub const COLOUR_WORDS: [&str; MAX_SERIES] = ["blue", "orange", "green", "vermillion"];

// The plot area, inside the margins.
const PLOT_X0: usize = 84;
const PLOT_X1: usize = WIDTH - 17;
const PLOT_Y0: usize = 28;
const PLOT_Y1: usize = HEIGHT - 29;

/// Why a chart was not drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartError {
    /// A label has a character outside the glyph set, or is too wide.
    Label,
    /// The value range cannot be drawn (not finite, or empty).
    Range,
    /// The PNG would be over [`PNG_CAP_BYTES`].
    TooLarge,
    /// More series or buckets than allowed.
    TooMany,
    /// The PNG writer refused the picture.
    Png(png::PngError),
}

impl From<NoGlyph> for ChartError {
    fn from(_: NoGlyph) -> Self {
        ChartError::Label
    }
}

/// A picture of indexed pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canvas {
    px: Vec<u8>,
}

impl Default for Canvas {
    fn default() -> Self {
        Canvas::new()
    }
}

impl Canvas {
    /// A white picture of [`WIDTH`] by [`HEIGHT`].
    #[must_use]
    pub fn new() -> Self {
        Canvas {
            px: vec![WHITE; WIDTH * HEIGHT],
        }
    }

    /// The pixels, row by row, as palette indexes.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.px
    }

    /// The palette the pixels index.
    #[must_use]
    pub fn palette() -> &'static [[u8; 3]] {
        &PALETTE
    }

    fn set(&mut self, x: usize, y: usize, c: u8) {
        if x < WIDTH && y < HEIGHT {
            if let Some(p) = self.px.get_mut(y * WIDTH + x) {
                *p = c;
            }
        }
    }

    fn fill(&mut self, x0: usize, y0: usize, x1: usize, y1: usize, c: u8) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.set(x, y, c);
            }
        }
    }

    /// Draws `s` with its top-left corner at (`x`, `y`). Every character
    /// must be in the glyph set: a string with any other is refused whole,
    /// before a pixel is drawn, never drawn with a stand-in.
    pub fn text(&mut self, x: usize, y: usize, s: &str, c: u8) -> Result<(), NoGlyph> {
        font::check(s)?;
        for (i, ch) in s.chars().enumerate() {
            let Some(rows) = font::glyph(ch) else {
                return Err(NoGlyph);
            };
            for (dy, row) in rows.iter().enumerate() {
                for dx in 0..GLYPH_W {
                    if row & (1 << (GLYPH_W - 1 - dx)) != 0 {
                        self.set(x + i * ADVANCE + dx, y + dy, c);
                    }
                }
            }
        }
        Ok(())
    }

    /// The picture as a PNG, or an error when it is over [`PNG_CAP_BYTES`].
    pub fn to_png(&self) -> Result<Vec<u8>, ChartError> {
        let bytes = png::encode(WIDTH as u32, HEIGHT as u32, &PALETTE, &self.px)
            .map_err(ChartError::Png)?;
        if bytes.len() > PNG_CAP_BYTES {
            return Err(ChartError::TooLarge);
        }
        Ok(bytes)
    }
}

/// One bucket of a series: the readings at positions `first..end`, and the
/// minimum, mean and maximum of their values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bucket {
    /// The first reading position in the bucket.
    pub first: usize,
    /// One past the last.
    pub end: usize,
    /// The smallest value.
    pub min: f64,
    /// The mean value.
    pub mean: f64,
    /// The largest value.
    pub max: f64,
}

/// Cuts `values` (the readings at positions `from..`) into at most
/// [`MAX_BUCKETS`] buckets of consecutive readings, as even as integers
/// allow: bucket `i` of `b` holds `i * n / b .. (i + 1) * n / b`. No values,
/// no buckets.
#[must_use]
pub fn bucketize(values: &[f64], from: usize) -> Vec<Bucket> {
    let n = values.len();
    let b = n.min(MAX_BUCKETS);
    let mut out = Vec::with_capacity(b);
    for i in 0..b {
        let lo = i * n / b;
        let hi = (i + 1) * n / b;
        let Some(slice) = values.get(lo..hi).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut min = slice[0];
        let mut max = slice[0];
        let mut sum = 0.0;
        for v in slice {
            min = min.min(*v);
            max = max.max(*v);
            sum += *v;
        }
        out.push(Bucket {
            first: from + lo,
            end: from + hi,
            min,
            mean: sum / slice.len() as f64,
            max,
        });
    }
    out
}

/// One series to draw: its (already drawable) label and its buckets.
#[derive(Debug, Clone)]
pub struct SeriesDraw {
    /// The label beside the colour swatch. Glyph set only.
    pub label: String,
    /// The buckets, oldest first.
    pub buckets: Vec<Bucket>,
}

/// What a band chart shows.
#[derive(Debug, Clone)]
pub struct BandSpec {
    /// One to [`MAX_SERIES`] series.
    pub series: Vec<SeriesDraw>,
    /// The value at the bottom of the plot.
    pub y_lo: f64,
    /// The value at the top of the plot.
    pub y_hi: f64,
    /// The bottom label: a host-formatted decimal, or a closed word.
    pub y_lo_label: String,
    /// The top label.
    pub y_hi_label: String,
    /// The reading position at the left edge.
    pub x_lo: usize,
    /// The reading position at the right edge (the last one drawn).
    pub x_hi: usize,
}

fn y_of(spec: &BandSpec, v: f64) -> usize {
    let frac = ((v - spec.y_lo) / (spec.y_hi - spec.y_lo)).clamp(0.0, 1.0);
    let rows = (PLOT_Y1 - PLOT_Y0) as f64;
    PLOT_Y1 - (frac * rows).round() as usize
}

/// A bucket's column: the x pixel of the middle of its readings.
fn x_of(spec: &BandSpec, b: &Bucket) -> usize {
    let width = PLOT_X1 - PLOT_X0;
    let span = spec.x_hi.saturating_sub(spec.x_lo) as u64;
    if span == 0 {
        return PLOT_X0 + width / 2;
    }
    // Twice the middle position, so a bucket of even length is centred.
    let mid2 = (b.first + b.end).saturating_sub(1) as u64;
    let rel = mid2.saturating_sub(2 * spec.x_lo as u64).min(2 * span);
    let inner = (width - 8) as u64;
    PLOT_X0 + 4 + (rel * inner / (2 * span)) as usize
}

/// Draws a band chart: for each bucket a vertical bar from its minimum to
/// its maximum and a short mark at its mean, one colour per series, with
/// axes, the y-axis end values, the x-axis end positions and the series
/// labels. Refuses (`Err`) a label outside the glyph set or too wide, a range
/// that is not finite and increasing, and more series or buckets than the
/// limits.
pub fn draw_band(spec: &BandSpec) -> Result<Canvas, ChartError> {
    if spec.series.is_empty()
        || spec.series.len() > MAX_SERIES
        || spec.series.iter().any(|s| s.buckets.len() > MAX_BUCKETS)
    {
        return Err(ChartError::TooMany);
    }
    if !(spec.y_lo.is_finite() && spec.y_hi.is_finite() && spec.y_hi > spec.y_lo)
        || !(spec.y_hi - spec.y_lo).is_finite()
        || spec.x_hi < spec.x_lo
    {
        return Err(ChartError::Range);
    }
    let mut c = Canvas::new();
    // Grid, then axes.
    for k in 0..=4 {
        let y = PLOT_Y1 - k * (PLOT_Y1 - PLOT_Y0) / 4;
        c.fill(PLOT_X0, y, PLOT_X1, y, GREY);
    }
    c.fill(PLOT_X0, PLOT_Y0, PLOT_X0, PLOT_Y1, BLACK);
    c.fill(PLOT_X0, PLOT_Y1, PLOT_X1, PLOT_Y1, BLACK);
    // Bands.
    for (si, s) in spec.series.iter().enumerate() {
        let colour = FIRST_SERIES + si as u8;
        for b in &s.buckets {
            if ![b.min, b.mean, b.max].iter().all(|v| v.is_finite()) {
                return Err(ChartError::Range);
            }
            let x = (x_of(spec, b) + 2 * si).saturating_sub(3);
            let (top, bottom) = (y_of(spec, b.max), y_of(spec, b.min));
            c.fill(x, top, x + 1, bottom, colour);
            let m = y_of(spec, b.mean);
            c.fill(x.saturating_sub(1), m, x + 2, m, colour);
        }
    }
    // Labels. Each is checked whole before it is drawn.
    let wide = |s: &str, max: usize| {
        if s.chars().count() > max {
            Err(ChartError::Label)
        } else {
            Ok(())
        }
    };
    wide(&spec.y_hi_label, MAX_Y_LABEL)?;
    wide(&spec.y_lo_label, MAX_Y_LABEL)?;
    let right = PLOT_X0 - 5;
    c.text(
        right.saturating_sub(font::text_width(&spec.y_hi_label)),
        PLOT_Y0 - 3,
        &spec.y_hi_label,
        BLACK,
    )?;
    c.text(
        right.saturating_sub(font::text_width(&spec.y_lo_label)),
        PLOT_Y1 - GLYPH_H + 3,
        &spec.y_lo_label,
        BLACK,
    )?;
    let (x_lo, x_hi) = (spec.x_lo.to_string(), spec.x_hi.to_string());
    let row = PLOT_Y1 + 8;
    c.text(PLOT_X0, row, &x_lo, BLACK)?;
    c.text(
        PLOT_X1.saturating_sub(font::text_width(&x_hi)),
        row,
        &x_hi,
        BLACK,
    )?;
    let caption = "reading position";
    c.text(
        (PLOT_X0 + PLOT_X1).saturating_sub(font::text_width(caption)) / 2,
        row,
        caption,
        BLACK,
    )?;
    for (si, s) in spec.series.iter().enumerate() {
        wide(&s.label, MAX_SERIES_LABEL)?;
        let x = 4 + si * 158;
        c.fill(x, 8, x + 7, 15, FIRST_SERIES + si as u8);
        c.text(x + 12, 9, &s.label, BLACK)?;
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::png::tests::decode;
    use super::*;

    fn series(label: &str, vals: &[f64], from: usize) -> SeriesDraw {
        SeriesDraw {
            label: label.to_owned(),
            buckets: bucketize(vals, from),
        }
    }

    fn spec(series: Vec<SeriesDraw>, x_lo: usize, x_hi: usize) -> BandSpec {
        BandSpec {
            series,
            y_lo: -1.0,
            y_hi: 1.0,
            y_lo_label: "-1".to_owned(),
            y_hi_label: "1".to_owned(),
            x_lo,
            x_hi,
        }
    }

    /// A deterministic spread of values in -1..1.
    fn noise(seed: u64, n: usize) -> Vec<f64> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % 20_001) as f64 / 10_000.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn buckets_are_at_most_64_and_cover_every_reading_once() {
        for n in [1usize, 2, 63, 64, 65, 100, 127, 128, 129, 1000, 4097] {
            let vals: Vec<f64> = (0..n).map(|i| i as f64).collect();
            let b = bucketize(&vals, 10);
            assert_eq!(b.len(), n.min(64), "n {n}");
            assert_eq!(b[0].first, 10);
            assert_eq!(b[b.len() - 1].end, 10 + n);
            for w in b.windows(2) {
                assert_eq!(w[0].end, w[1].first, "n {n}: contiguous");
            }
            for x in &b {
                assert!(x.end > x.first);
            }
        }
        assert!(bucketize(&[], 0).is_empty());
    }

    #[test]
    fn bucket_min_mean_max_are_right() {
        let b = bucketize(&[1.0, 5.0, 3.0, -2.0, 4.0, 4.0], 0);
        assert_eq!(b.len(), 6, "one reading each up to 64");
        assert_eq!((b[0].min, b[0].mean, b[0].max), (1.0, 1.0, 1.0));
        // 130 readings into 64 buckets: sizes 2 or 3.
        let vals: Vec<f64> = (0..130).map(f64::from).collect();
        let b = bucketize(&vals, 0);
        assert_eq!(b.len(), 64);
        for x in &b {
            assert_eq!(x.min, x.first as f64);
            assert_eq!(x.max, (x.end - 1) as f64);
            assert!((x.mean - (x.min + x.max) / 2.0).abs() < 1e-9);
        }
        let b = bucketize(&[2.0, -4.0, 5.0], 7);
        assert_eq!(b.len(), 3);
        let one = bucketize(&vals[..1], 3);
        assert_eq!(one[0].first, 3);
    }

    #[test]
    fn a_chart_decodes_to_the_pixels_that_were_drawn() {
        let v = noise(1, 200);
        let s = spec(vec![series("rd-1 meter/volts", &v, 0)], 0, 199);
        let canvas = draw_band(&s).unwrap();
        let png = canvas.to_png().unwrap();
        let d = decode(&png).unwrap();
        assert_eq!((d.width, d.height), (WIDTH as u32, HEIGHT as u32));
        assert_eq!(d.palette, Canvas::palette());
        assert_eq!(d.pixels, canvas.pixels());
        // The picture has the series colour and black text and axes in it.
        for colour in [BLACK, FIRST_SERIES] {
            assert!(canvas.pixels().contains(&colour), "{colour}");
        }
        assert_eq!(canvas.pixels()[0], WHITE);
    }

    #[test]
    fn the_largest_chart_stays_under_the_byte_cap() {
        let mut worst = 0;
        for seed in 1..=6u64 {
            let series_list: Vec<SeriesDraw> = (0..4)
                .map(|i| {
                    let vals: Vec<f64> = if seed == 6 {
                        // Every bucket spans the whole range, alternating.
                        (0..640)
                            .map(|k| if (k / 5 + i) % 2 == 0 { 1.0 } else { -1.0 })
                            .collect()
                    } else {
                        noise(seed * 31 + i as u64, 64 * (1 + seed as usize))
                    };
                    series("rd-9 abcdefghij/klmno", &vals, 0)
                })
                .collect();
            assert!(series_list.iter().all(|s| s.buckets.len() == 64));
            let canvas = draw_band(&spec(series_list, 0, 639)).unwrap();
            let png = canvas.to_png().unwrap();
            worst = worst.max(png.len());
            assert!(png.len() <= PNG_CAP_BYTES, "{}", png.len());
            assert_eq!(decode(&png).unwrap().pixels, canvas.pixels());
        }
        eprintln!("largest chart png: {worst} bytes (cap {PNG_CAP_BYTES})");
    }

    #[test]
    fn a_picture_over_the_cap_is_refused() {
        // Noise in every pixel cannot fit.
        let mut c = Canvas::new();
        let mut x = 88172645463325252u64;
        for p in &mut c.px {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *p = (x % 7) as u8;
        }
        assert_eq!(c.to_png(), Err(ChartError::TooLarge));
    }

    #[test]
    fn a_label_outside_the_glyph_set_is_refused_and_draws_nothing() {
        let mut c = Canvas::new();
        for bad in ["A", "rd-1 <b>", "line\nbreak", "\u{b0}C", "ok\u{202e}"] {
            assert_eq!(c.text(10, 10, bad, BLACK), Err(NoGlyph), "{bad:?}");
            assert_eq!(c, Canvas::new(), "{bad:?}: nothing drawn");
        }
        assert!(c.text(10, 10, "rd-1 ok", BLACK).is_ok());
        assert_ne!(c, Canvas::new());
        // Through the chart: any label slot refuses.
        let ok = || series("rd-1 a", &[0.0, 0.5], 0);
        let mut s = spec(vec![ok()], 0, 1);
        s.series[0].label = "Volts".to_owned();
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Label);
        let mut s = spec(vec![ok()], 0, 1);
        s.y_hi_label = "1e3 V".to_owned();
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Label);
        let mut s = spec(vec![ok()], 0, 1);
        s.y_lo_label = "0.00000000000000".to_owned();
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Label);
        let mut s = spec(vec![ok()], 0, 1);
        s.series[0].label = "a".repeat(MAX_SERIES_LABEL + 1);
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Label);
    }

    #[test]
    fn limits_and_ranges_are_errors_not_panics() {
        let one = || series("rd-1 a", &[0.0, 0.5], 0);
        assert_eq!(
            draw_band(&spec(vec![], 0, 1)).unwrap_err(),
            ChartError::TooMany
        );
        let five = (0..5).map(|_| one()).collect();
        assert_eq!(
            draw_band(&spec(five, 0, 1)).unwrap_err(),
            ChartError::TooMany
        );
        let mut s = spec(vec![one()], 0, 1);
        s.y_hi = s.y_lo;
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Range);
        s.y_hi = f64::NAN;
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Range);
        let mut s = spec(vec![one()], 0, 1);
        s.y_lo = -f64::MAX;
        s.y_hi = f64::MAX;
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Range);
        let mut s = spec(vec![one()], 5, 1);
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Range);
        s.x_lo = 1;
        s.series[0].buckets[0].mean = f64::INFINITY;
        assert_eq!(draw_band(&s).unwrap_err(), ChartError::Range);
        // One reading: a single column, no division by zero.
        let s = spec(vec![series("rd-1 a", &[0.25], 4)], 4, 4);
        assert!(draw_band(&s).is_ok());
    }
}
