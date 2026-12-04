//! The `render` tool's logic (T.R.I.A.G.E. design, section 7.5): a chart of
//! stored readings, drawn by the host, as a PNG with a text legend.
//!
//! Only the `band` kind is served: per bucket of consecutive readings, the
//! minimum, the mean and the maximum, in at most [`MAX_BUCKETS`] buckets and
//! [`MAX_SERIES`] series. The picture holds digits, closed-vocabulary words
//! and host-minted ids only (see [`crate::chart::font`]); a source id the
//! glyph set cannot draw is drawn as a host-minted placeholder (`s1`) and the
//! legend says so. The legend repeats what the picture shows, with every
//! number a host-formatted decimal.
//!
//! The legend and the picture carry the instruments' own values, so a
//! successful chart reports to the caller's taint latch before it is built,
//! as `session_query` does for the same handle (#411). The design's section 8
//! frees bucketed charts only with the latch widening proposed for phase E;
//! until then the coded rule stands. A refusal reports nothing. The result is
//! an image block and a text block, with no `outputSchema` and no
//! `structuredContent` (section 6.1).

use serde::Deserialize;
use serde_json::Value;

use sawbones_mcp::sterile::Sterile;
use sawbones_mcp::store::{Handle, HandleKind, Store};
use sawbones_mcp::{Envelope, Latch};
use sawbones_reading::{Reading, Unit};
use sawbones_supervisor::Origin;

use crate::chart::{
    self, bucketize, font, BandSpec, Bucket, ChartError, SeriesDraw, COLOUR_WORDS, HEIGHT,
    MAX_BUCKETS, MAX_SERIES, MAX_SERIES_LABEL, MAX_Y_LABEL, PNG_CAP_BYTES, WIDTH,
};
use crate::shape::{format_decimal, format_decimal_marked, Vocab};
use crate::tools::{dec_text, unit_text, Snapshot};

/// The most handles one call may name.
pub const MAX_HANDLES: usize = 4;

/// The chart kinds the tool's schema names, and the ones this build draws.
pub const KINDS: [&str; 3] = ["band", "bars", "histogram"];
/// The kinds served.
pub const SERVED_KINDS: [&str; 1] = ["band"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    from_handles: Vec<String>,
    #[serde(default)]
    from: Option<u32>,
    #[serde(default)]
    to: Option<u32>,
    #[serde(default)]
    kind: Option<String>,
}

/// A tool error with a code word, in the text half only: the tool has no
/// structured half. Nothing the client sent is echoed back.
fn fail(code: &str, reason: &str) -> Envelope {
    Envelope::error(&format!("render: {code}: {reason}"))
}

/// One series: a channel of one handle, over the window.
struct Series {
    handle: Handle,
    source: String,
    quantity: String,
    unit: Option<Unit>,
    /// Position of the first reading drawn.
    first: usize,
    count: usize,
    min_text: String,
    max_text: String,
    min: f64,
    max: f64,
    mean: f64,
    slope: f64,
    buckets: Vec<Bucket>,
}

impl Series {
    /// One past the last position.
    fn end(&self) -> usize {
        self.first + self.count
    }
}

/// The series from one channel's readings in `from..to`, or `None` when the
/// window holds none.
fn series_of(handle: Handle, readings: &[Reading], from: usize, to: usize) -> Option<Series> {
    let to = to.min(readings.len());
    if from >= to {
        return None;
    }
    let window = readings.get(from..to)?;
    let last = window.last()?;
    let values: Vec<f64> = window.iter().map(|r| r.value().as_f64()).collect();
    let mut lo = window.first()?;
    let mut hi = lo;
    for r in window {
        if r.value().as_f64() < lo.value().as_f64() {
            lo = r;
        }
        if r.value().as_f64() > hi.value().as_f64() {
            hi = r;
        }
    }
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    Some(Series {
        handle,
        source: last.source_id().as_str().to_owned(),
        quantity: last.quantity().as_str().to_owned(),
        unit: last.unit().cloned(),
        first: from,
        count: window.len(),
        min_text: lo.value().text().to_owned(),
        max_text: hi.value().text().to_owned(),
        min: lo.value().as_f64(),
        max: hi.value().as_f64(),
        mean,
        slope: slope(&values),
        buckets: bucketize(&values, from),
    })
}

/// The least-squares slope of `values` against their position, per reading
/// position. One reading, or none: 0.
#[must_use]
pub fn slope(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let n = values.len() as f64;
    let xbar = (n - 1.0) / 2.0;
    let ybar = values.iter().sum::<f64>() / n;
    let (mut num, mut den) = (0.0, 0.0);
    for (i, y) in values.iter().enumerate() {
        let dx = i as f64 - xbar;
        num += dx * (y - ybar);
        den += dx * dx;
    }
    num / den
}

/// A number the host computed, as a decimal in the design's grammar: twelve
/// significant digits, trailing zeros dropped. `None` when it is not finite
/// or cannot be written within bounds.
#[must_use]
pub fn computed_decimal(x: f64) -> Option<String> {
    if !x.is_finite() {
        return None;
    }
    let e = format!("{x:.11e}");
    let (mantissa, exp) = e.split_once('e')?;
    let mantissa = if mantissa.contains('.') {
        mantissa.trim_end_matches('0').trim_end_matches('.')
    } else {
        mantissa
    };
    format_decimal_marked(&format!("{mantissa}e{exp}")).map(|(d, _)| d)
}

fn computed_text(x: f64) -> String {
    computed_decimal(x).unwrap_or_else(|| "(not representable)".to_owned())
}

/// The label drawn for series `k` (from 1): its handle and source id when
/// the source is a member of the host's vocabularies, is drawable and fits,
/// else the handle and the host-minted placeholder `s<k>`. The second value
/// is whether the placeholder was used.
fn series_label(vocab: &Vocab, s: &Series, k: usize) -> (String, bool) {
    let member = Sterile::joined(&vocab.names, &vocab.channels, &s.source).is_some();
    let real = format!("{} {}", s.handle, s.source);
    if member && font::is_drawable(&real) && real.chars().count() <= MAX_SERIES_LABEL {
        (real, false)
    } else {
        (format!("{} s{k}", s.handle), true)
    }
}

/// An axis end label: the reading's own text as a design decimal, or a
/// closed phrase when it cannot be written or does not fit.
fn axis_label(text: &str) -> String {
    match format_decimal(text) {
        Some(d) if d.chars().count() <= MAX_Y_LABEL => d,
        Some(_) => "see legend".to_owned(),
        None => "n/a".to_owned(),
    }
}

fn chart_failure(e: ChartError) -> Envelope {
    match e {
        ChartError::TooLarge => fail(
            "chart_too_large",
            &format!("the picture would be over the {PNG_CAP_BYTES}-byte cap"),
        ),
        ChartError::Range => fail(
            "not_drawable",
            "the values cannot be drawn on one axis (not finite, or the range is too wide)",
        ),
        ChartError::Label | ChartError::TooMany | ChartError::Png(_) => {
            fail("not_drawable", "the chart could not be drawn")
        }
    }
}

/// Runs the tool on `store` and `vocab`. A chart that is drawn reports to
/// `latch` (#411); a refusal does not.
pub fn run<L: Latch + ?Sized>(
    store: &Store<Snapshot>,
    vocab: &Vocab,
    latch: &mut L,
    arguments: Value,
) -> Envelope {
    let a: Args = match serde_json::from_value(arguments) {
        Ok(a) => a,
        Err(_) => {
            return fail(
                "invalid_arguments",
                "it takes from_handles (1 to 4 handles, rd-N), from and to (optional integers) and kind (optional), and no other field",
            );
        }
    };
    if a.from_handles.is_empty() || a.from_handles.len() > MAX_HANDLES {
        return fail(
            "invalid_arguments",
            "from_handles takes from 1 to 4 handles",
        );
    }
    match a.kind.as_deref() {
        None | Some("band") => {}
        Some(k) if KINDS.contains(&k) => {
            return fail(
                "kind_not_served",
                "only the band kind is served by this build (minimum, mean and maximum per bucket); bars and histogram are not served yet",
            );
        }
        Some(_) => {
            return fail(
                "invalid_arguments",
                "kind is one of band, bars, histogram; only band is served",
            );
        }
    }
    let mut handles: Vec<Handle> = Vec::new();
    for text in &a.from_handles {
        let Some(h) = Handle::parse(text).filter(|h| h.kind() == HandleKind::Read) else {
            return fail("bad_handle", "not a handle: expected rd-N");
        };
        if handles.contains(&h) {
            return fail("invalid_arguments", "a handle is named twice");
        }
        handles.push(h);
    }
    let from = a.from.map_or(0, |f| f as usize);
    let mut series: Vec<Series> = Vec::new();
    for h in handles {
        let Some((_, snapshot)) = store.get(h) else {
            return fail("no_such_handle", "no such handle in this session");
        };
        for (_, readings) in &snapshot.channels {
            let to = a.to.map_or(readings.len(), |t| t as usize);
            if let Some(s) = series_of(h, readings, from, to) {
                if series.len() == MAX_SERIES {
                    return fail(
                        "too_many_series",
                        "more than 4 series (one per channel of each handle) have readings in the window; name fewer handles: a chart holds at most 4",
                    );
                }
                series.push(s);
            }
        }
    }
    if series.is_empty() {
        return fail(
            "empty_window",
            "empty window: no channel has readings there",
        );
    }

    // The shared axes.
    let x_lo = series.iter().map(|s| s.first).min().unwrap_or(0);
    let x_hi = series.iter().map(|s| s.end() - 1).max().unwrap_or(x_lo);
    let mut lo = &series[0];
    let mut hi = &series[0];
    for s in &series {
        if s.min < lo.min {
            lo = s;
        }
        if s.max > hi.max {
            hi = s;
        }
    }
    let (mut y_lo, mut y_hi) = (lo.min, hi.max);
    let (mut y_lo_label, mut y_hi_label) = (axis_label(&lo.min_text), axis_label(&hi.max_text));
    let flat = y_lo >= y_hi;
    if flat {
        // A flat chart: open the axis one unit each way so the line is
        // drawn in the middle, and label the ends as drawn.
        y_lo -= 1.0;
        y_hi += 1.0;
        y_lo_label = computed_decimal(y_lo).map_or_else(|| "n/a".to_owned(), |d| axis_label(&d));
        y_hi_label = computed_decimal(y_hi).map_or_else(|| "n/a".to_owned(), |d| axis_label(&d));
    }
    let labels: Vec<(String, bool)> = series
        .iter()
        .enumerate()
        .map(|(i, s)| series_label(vocab, s, i + 1))
        .collect();
    let spec = BandSpec {
        series: series
            .iter()
            .zip(&labels)
            .map(|(s, (label, _))| SeriesDraw {
                label: label.clone(),
                buckets: s.buckets.clone(),
            })
            .collect(),
        y_lo,
        y_hi,
        y_lo_label,
        y_hi_label,
        x_lo,
        x_hi,
    };
    let png = match chart::draw_band(&spec).and_then(|c| c.to_png()) {
        Ok(p) => p,
        Err(e) => return chart_failure(e),
    };

    // The text half.
    let mut env = Envelope::default();
    env.host(format!(
        "chart: {} series drawn as bands (per bucket a bar from the lowest to the highest value, with a mark at the mean), readings {x_lo}..{} from {} handle(s); one {WIDTH}x{HEIGHT} PNG ({} bytes) comes with this text",
        series.len(),
        x_hi + 1,
        a.from_handles.len(),
        png.len(),
    ));
    // The axes and the series lines carry the instruments' values: the latch
    // hears of them first (#411).
    env.claim(&mut *latch, Origin::Device, format!(
        "axes: x is reading position {x_lo} to {x_hi}, bucketed (at most {MAX_BUCKETS} buckets per series); y is the value, one axis shared by every series, {} at the bottom to {} at the top",
        if flat { computed_text(y_lo) } else { dec_text(&lo.min_text) },
        if flat { computed_text(y_hi) } else { dec_text(&hi.max_text) },
    ));
    for (i, (s, (label, placeholder))) in series.iter().zip(&labels).enumerate() {
        let source = if Sterile::joined(&vocab.names, &vocab.channels, &s.source).is_some() {
            s.source.as_str()
        } else {
            "(source id outside the table)"
        };
        let quantity = if Sterile::member(&vocab.quantities, &s.quantity).is_some() {
            s.quantity.as_str()
        } else {
            "(quantity outside the table)"
        };
        let mut line = format!(
            "series {} ({}), drawn as {label}: {}, source {source}, quantity {quantity}, unit {}, {} reading(s) at positions {}..{}, min {}, max {}, mean {}, slope {} per reading position, {} bucket(s)",
            i + 1,
            COLOUR_WORDS.get(i).copied().unwrap_or("unnamed"),
            s.handle,
            unit_text(vocab, s.unit.as_ref()),
            s.count,
            s.first,
            s.end(),
            dec_text(&s.min_text),
            dec_text(&s.max_text),
            computed_text(s.mean),
            computed_text(s.slope),
            s.buckets.len(),
        );
        if *placeholder {
            line.push_str(&format!(
                "; the picture shows s{} for the source id, which it cannot draw",
                i + 1
            ));
        }
        env.claim(&mut *latch, Origin::Device, line);
    }
    env.host(
        "values are what the instruments reported, not measurements; the picture holds digits, words from the host's tables and host-made ids only".to_owned(),
    );
    env.image_png(png);
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computed_numbers_are_design_decimals_without_floats_or_exponents() {
        for (x, want) in [
            (0.0, "0"),
            (0.5, "0.5"),
            (-0.25, "-0.25"),
            (100.0, "100"),
            (1.0 / 3.0, "0.333333333333"),
            (-1234.5, "-1234.5"),
            (1e-9, "0.000000001"),
            (123_456_789.0, "123456789"),
        ] {
            let got = computed_decimal(x).unwrap();
            assert_eq!(got, want, "{x}");
            assert!(sawbones_mcp::sterile::is_design_decimal(&got), "{got}");
        }
        assert_eq!(computed_decimal(f64::NAN), None);
        assert_eq!(computed_decimal(f64::INFINITY), None);
        assert_eq!(computed_decimal(1e300), None);
        assert_eq!(computed_text(f64::NAN), "(not representable)");
    }

    #[test]
    fn the_slope_is_per_reading_position() {
        assert_eq!(slope(&[]), 0.0);
        assert_eq!(slope(&[4.0]), 0.0);
        assert!((slope(&[1.0, 3.0, 5.0, 7.0]) - 2.0).abs() < 1e-12);
        assert!((slope(&[9.0, 6.0, 3.0]) + 3.0).abs() < 1e-12);
        assert_eq!(slope(&[5.0, 5.0, 5.0]), 0.0);
    }

    #[test]
    fn axis_labels_are_decimals_or_closed_phrases() {
        assert_eq!(axis_label("5.0123"), "5.0123");
        assert_eq!(axis_label("-0.5"), "-0.5");
        assert_eq!(axis_label("1e3"), "1000");
        assert_eq!(axis_label("0.0000000012345"), "see legend");
        assert_eq!(axis_label("1e500"), "n/a");
        for s in ["5.0123", "-0.5", "see legend", "n/a"] {
            assert!(font::is_drawable(s));
        }
    }

    #[test]
    fn the_served_kinds_are_listed_in_the_schema_words() {
        assert!(KINDS.contains(&SERVED_KINDS[0]));
    }
}
