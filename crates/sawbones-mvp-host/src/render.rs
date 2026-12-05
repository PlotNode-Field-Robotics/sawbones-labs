//! The `render` tool's logic (T.R.I.A.G.E. design, section 7.5): a chart of
//! stored readings, drawn by the host, as a PNG with a text legend.
//!
//! Three bucketed kinds are served, in at most [`MAX_BUCKETS`] buckets (or
//! bins) and [`MAX_SERIES`] series:
//!
//! - `band` (the default): per bucket of consecutive readings, the minimum,
//!   the mean and the maximum.
//! - `bars`: per bucket of consecutive readings, a bar from the baseline
//!   (zero when zero is on the axis, else the axis end nearer to it) to the
//!   mean.
//! - `histogram`: how many readings of each series fall in each of up to 64
//!   equal-width value bins, from the lowest to the highest value in the
//!   window.
//!
//! The picture holds digits, closed-vocabulary words and host-minted ids
//! only (see [`crate::chart::font`]); a source id the glyph set cannot draw
//! is drawn as a host-minted placeholder (`s1`) and the legend says so. The
//! legend repeats what the picture shows, with every number a host-formatted
//! decimal. The lowest and highest values, in the legend and on the axes, are
//! chosen by exact decimal comparison of the instruments' own text and
//! written from that text: one source for both (#408).
//!
//! The legend and the picture carry the instruments' own values, so a
//! successful chart reports to the caller's taint latch before it is built,
//! as `session_query` does for the same handle (#411). The design's section 8
//! frees bucketed charts only with the latch widening proposed for phase E;
//! until then the coded rule stands. A refusal reports nothing. The result is
//! an image block and a text block, with no `outputSchema` and no
//! `structuredContent` (section 6.1). So a refusal is coded in its text only,
//! `render: <code>: <reason>`, and carries no structured half either (#408).
//!
//! Every bucketed value a chart returns (one bucket of one series, see
//! [`crate::budget`]) is charged to the caller's per-source budget of
//! [`BUCKET_BUDGET_PER_SOURCE_PER_HOUR`] a rolling hour (design 7.3, #418),
//! after the picture is drawn and before the result is built and the latch is
//! told. A call that would go past any source's budget is refused whole with
//! `bucket_budget_spent`; a refusal charges nothing and reports nothing. The
//! legend says what is left. The budget is in memory: a restart refills it.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use sawbones_mcp::sterile::Sterile;
use sawbones_mcp::store::{Handle, HandleKind};
use sawbones_mcp::{Envelope, Latch};
use sawbones_reading::{Unit, UtcNanos};
use sawbones_supervisor::Origin;

use crate::budget::{BucketBudget, BUCKET_BUDGET_PER_SOURCE_PER_HOUR};
use crate::chart::{
    self, bars_baseline, bin_count, bin_of, bucketize, font, BandSpec, Bucket, ChartError,
    HistDraw, HistSpec, SeriesDraw, XAxis, COLOUR_WORDS, HEIGHT, MAX_BUCKETS, MAX_SERIES,
    MAX_SERIES_LABEL, MAX_Y_LABEL, PNG_CAP_BYTES, TIME_CAPTION, WIDTH,
};
use crate::handles::Fact;
use crate::shape::{format_decimal, format_decimal_marked, Vocab};
use crate::store::decimal;
use crate::tools::{dec_text, unit_text};

/// The most handles one call may name.
pub const MAX_HANDLES: usize = 4;

/// The longest time window, in seconds: a week. The store's retention is
/// shorter, so a longer window would add nothing a caller could get.
pub const MAX_WINDOW_S: u32 = 7 * 24 * 3600;

/// The chart kinds the tool's schema names, all served.
pub const KINDS: [&str; 3] = ["band", "bars", "histogram"];

/// A chart kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Band,
    Bars,
    Histogram,
}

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
    #[serde(default)]
    window: Option<Window>,
}

/// Design 7.3's window form. Only `last_s` is served.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    last_s: u32,
}

/// A time window over the named handles' readings, in receive time (unix
/// nanoseconds): `start..=end`, cut into [`MAX_BUCKETS`] buckets of `width`.
///
/// **Lead's reading (#434, recorded in the PR).** A handle is a fixed set
/// of readings, so `last_s` counts back from the newest reading among the
/// handles named, not from the moment of the call: a chart of an old handle
/// is the same chart tomorrow, and never empty because time has passed.
#[derive(Debug, Clone, Copy)]
struct TimeWindow {
    last_s: u32,
    start: i64,
    end: i64,
    width: i64,
}

impl TimeWindow {
    fn new(last_s: u32, end: i64) -> Self {
        let span = i64::from(last_s) * 1_000_000_000;
        // Ceiling division: 64 buckets always cover the whole span.
        let width = (span + MAX_BUCKETS as i64 - 1) / MAX_BUCKETS as i64;
        TimeWindow {
            last_s,
            start: end.saturating_sub(span),
            end,
            width: width.max(1),
        }
    }

    fn holds(&self, t: i64) -> bool {
        (self.start..=self.end).contains(&t)
    }

    /// The bucket of instant `t` (in the window): the newest instant falls
    /// in the last bucket.
    fn bucket_of(&self, t: i64) -> usize {
        let i = (i128::from(t) - i128::from(self.start)) / i128::from(self.width);
        usize::try_from(i).unwrap_or(0).min(MAX_BUCKETS - 1)
    }
}

/// Cuts `points` (receive time, value), all inside `w`, into buckets of
/// `w`'s fixed width: per bucket that holds a reading, its index (`first`,
/// with `end` one more), minimum, mean and maximum. Empty buckets are left
/// out, so a gap in the readings shows as a gap in the chart.
fn time_buckets(points: &[(i64, f64)], w: &TimeWindow) -> Vec<Bucket> {
    let mut acc: Vec<Option<(u64, f64, f64, f64)>> = vec![None; MAX_BUCKETS];
    for &(t, v) in points {
        let slot = &mut acc[w.bucket_of(t)];
        match slot {
            None => *slot = Some((1, v, v, v)),
            Some((n, min, mean, max)) => {
                *n += 1;
                *min = min.min(v);
                *max = max.max(v);
                // A running mean, as in `series_of`.
                let k = *n as f64;
                *mean += v / k - *mean / k;
            }
        }
    }
    acc.into_iter()
        .enumerate()
        .filter_map(|(i, a)| {
            a.map(|(_, min, mean, max)| Bucket {
                first: i,
                end: i + 1,
                min,
                mean,
                max,
            })
        })
        .collect()
}

/// The least-squares slope of `points` (receive time in nanoseconds, value)
/// per second. `None` (undefined, not flat) when there are fewer than two
/// readings or all were received at one instant (#472).
#[must_use]
pub fn slope_per_second(points: &[(i64, f64)]) -> Option<f64> {
    let &(t0, _) = points.first()?;
    let xs: Vec<f64> = points
        .iter()
        .map(|&(t, _)| (i128::from(t) - i128::from(t0)) as f64 / 1e9)
        .collect();
    let n = points.len() as f64;
    let xbar = xs.iter().sum::<f64>() / n;
    let ybar = points.iter().map(|p| p.1).sum::<f64>() / n;
    let (mut num, mut den) = (0.0, 0.0);
    for (x, &(_, y)) in xs.iter().zip(points) {
        num += (x - xbar) * (y - ybar);
        den += (x - xbar) * (x - xbar);
    }
    (den > 0.0).then(|| num / den)
}

/// A tool error with a code word, in the text half only: the tool has no
/// structured half (design 6.1), so not [`Envelope::error_coded`]. Nothing
/// the client sent is echoed back.
fn fail(code: &str, reason: &str) -> Envelope {
    Envelope::error(&format!("render: {code}: {reason}"))
}

/// One series: a channel of one handle, over the window.
struct Series {
    handle: Handle,
    source: String,
    quantity: String,
    unit: Option<Unit>,
    /// Position of the first reading drawn. In time mode the readings of a
    /// series are those received in the window, so `first` and `end()` are not
    /// contiguous positions there (readings between them may fall outside the
    /// window); they only feed the position axis (#472).
    first: usize,
    count: usize,
    /// The lowest and highest values as the instrument wrote them, chosen
    /// by exact decimal comparison.
    min_text: String,
    max_text: String,
    min: f64,
    max: f64,
    mean: f64,
    /// `None` when undefined: time mode with every in-window reading at one
    /// receive time, or a single reading (#472).
    slope: Option<f64>,
    values: Vec<f64>,
    buckets: Vec<Bucket>,
}

impl Series {
    /// One past the last position.
    fn end(&self) -> usize {
        self.first + self.count
    }
}

/// Compares two decimal texts by value, exactly.
fn cmp_text(a: &str, b: &str) -> Ordering {
    decimal::cmp(a, b)
}

/// The series from one channel's readings in `from..to`, or `None` when the
/// window holds none.
fn series_of(handle: Handle, readings: &[Fact], from: usize, to: usize) -> Option<Series> {
    let to = to.min(readings.len());
    if from >= to {
        return None;
    }
    let window: Vec<&Fact> = readings.get(from..to)?.iter().collect();
    let mut s = series_from(handle, &window, from)?;
    s.slope = Some(slope(&s.values));
    s.buckets = bucketize(&s.values, from);
    Some(s)
}

/// The series from one channel's readings received inside `w`, bucketed by
/// time, or `None` when it has none there (#434).
fn series_in(handle: Handle, readings: &[Fact], w: &TimeWindow) -> Option<Series> {
    let first = readings
        .iter()
        .position(|r| w.holds(r.received_at.as_unix_nanos()))?;
    let picked: Vec<&Fact> = readings
        .iter()
        .filter(|r| w.holds(r.received_at.as_unix_nanos()))
        .collect();
    let mut s = series_from(handle, &picked, first)?;
    let points: Vec<(i64, f64)> = picked
        .iter()
        .map(|r| (r.received_at.as_unix_nanos(), r.value.as_f64()))
        .collect();
    s.slope = slope_per_second(&points);
    s.buckets = time_buckets(&points, w);
    Some(s)
}

/// What every series has, from the readings drawn (`window`, the first at
/// position `from`): source, count, exact min and max, mean. The slope and
/// buckets are the caller's.
fn series_from(handle: Handle, window: &[&Fact], from: usize) -> Option<Series> {
    let last = window.last()?;
    let values: Vec<f64> = window.iter().map(|r| r.value.as_f64()).collect();
    let mut lo = *window.first()?;
    let mut hi = lo;
    for &r in window {
        if cmp_text(r.value.text(), lo.value.text()).is_lt() {
            lo = r;
        }
        if cmp_text(r.value.text(), hi.value.text()).is_gt() {
            hi = r;
        }
    }
    // A running mean, each term divided before it is added: no sum to
    // overflow.
    let mut mean = 0.0;
    for (i, v) in values.iter().enumerate() {
        let n = (i + 1) as f64;
        mean += v / n - mean / n;
    }
    Some(Series {
        handle,
        source: last.source.clone(),
        quantity: last.quantity.clone(),
        unit: last.unit.clone(),
        first: from,
        count: window.len(),
        min_text: lo.value.text().to_owned(),
        max_text: hi.value.text().to_owned(),
        min: lo.value.as_f64(),
        max: hi.value.as_f64(),
        mean,
        slope: None,
        buckets: Vec::new(),
        values,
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

/// A source id the text may print: a member of the host's vocabularies, else
/// a closed phrase.
fn source_name(vocab: &Vocab, src: &str) -> String {
    if Sterile::joined(&vocab.names, &vocab.channels, src).is_some() {
        src.to_owned()
    } else {
        "(unlisted source)".to_owned()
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

/// Where a handle's readings come from: per channel, oldest first, or why
/// the handle is not served (a host-written reason). The tool layer looks in
/// the connection's own store first, then, in the daemon, at the handles the
/// principal kept across a restart, as `session_query` does (#407, #417).
pub type Resolve<'a> = dyn FnMut(Handle) -> Result<Vec<Vec<Fact>>, &'static str> + 'a;

/// Runs the tool on the readings `resolve` finds and `vocab`. A chart that
/// is drawn is charged to `budget` at `now` (#418) and reports to `latch`
/// (#411); a refusal does neither.
pub fn run<L: Latch + ?Sized>(
    resolve: &mut Resolve<'_>,
    vocab: &Vocab,
    latch: &mut L,
    budget: &mut BucketBudget,
    now: UtcNanos,
    arguments: Value,
) -> Envelope {
    let a: Args = match serde_json::from_value(arguments) {
        Ok(a) => a,
        Err(_) => {
            return fail(
                "invalid_arguments",
                "it takes from_handles (1 to 4 handles, rd-N), from and to (optional integers) or window ({\"last_s\": N}, optional), and kind (optional), and no other field",
            );
        }
    };
    if a.from_handles.is_empty() || a.from_handles.len() > MAX_HANDLES {
        return fail(
            "invalid_arguments",
            "from_handles takes from 1 to 4 handles",
        );
    }
    let kind = match a.kind.as_deref() {
        None | Some("band") => Kind::Band,
        Some("bars") => Kind::Bars,
        Some("histogram") => Kind::Histogram,
        Some(_) => {
            return fail("invalid_arguments", "kind is one of band, bars, histogram");
        }
    };
    let last_s = match &a.window {
        None => None,
        Some(_) if a.from.is_some() || a.to.is_some() => {
            return fail(
                "invalid_arguments",
                "window and from/to both choose the readings; give one of them",
            );
        }
        Some(w) if w.last_s == 0 || w.last_s > MAX_WINDOW_S => {
            return fail(
                "invalid_arguments",
                &format!("window.last_s is from 1 to {MAX_WINDOW_S} seconds"),
            );
        }
        Some(w) => Some(w.last_s),
    };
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
    let mut resolved: Vec<(Handle, Vec<Vec<Fact>>)> = Vec::new();
    for h in handles {
        match resolve(h) {
            Ok(c) => resolved.push((h, c)),
            Err(why) => return fail("no_such_handle", why),
        }
    }
    // A time window ends at the newest reading of the handles named.
    let tw = last_s.map(|last_s| {
        let end = resolved
            .iter()
            .flat_map(|(_, c)| c.iter().flatten())
            .map(|f| f.received_at.as_unix_nanos())
            .max()
            .unwrap_or(0);
        TimeWindow::new(last_s, end)
    });
    let mut series: Vec<Series> = Vec::new();
    // Every channel with readings in the window counts, so a refusal can
    // say how many there were.
    let mut found = 0usize;
    for (h, channels) in &resolved {
        let h = *h;
        for readings in channels {
            let picked = match &tw {
                Some(w) => series_in(h, readings, w),
                None => {
                    let to = a.to.map_or(readings.len(), |t| t as usize);
                    series_of(h, readings, from, to)
                }
            };
            if let Some(s) = picked {
                found += 1;
                if series.len() < MAX_SERIES {
                    series.push(s);
                }
            }
        }
    }
    if found > MAX_SERIES {
        return fail(
            "too_many_series",
            &format!(
                "{found} series (one per channel of each handle) have readings in the window, more than the {MAX_SERIES} a chart holds; name fewer handles"
            ),
        );
    }
    if series.is_empty() {
        return fail(
            "empty_window",
            "empty window: no channel has readings there",
        );
    }

    // The value range, shared by every series: the lowest and highest
    // values, by exact comparison of their text.
    let mut lo = &series[0];
    let mut hi = &series[0];
    for s in &series {
        if cmp_text(&s.min_text, &lo.min_text).is_lt() {
            lo = s;
        }
        if cmp_text(&s.max_text, &hi.max_text).is_gt() {
            hi = s;
        }
    }
    let (mut v_lo, mut v_hi) = (lo.min, hi.max);
    let (mut v_lo_label, mut v_hi_label) = (axis_label(&lo.min_text), axis_label(&hi.max_text));
    // Flat when the values are equal, or when they differ only beyond what
    // a double can hold (9007199254740992 and ...993): drawn as one level.
    let flat = cmp_text(&lo.min_text, &hi.max_text).is_ge() || v_lo >= v_hi;
    if flat {
        // A flat chart: open the axis one unit each way so the values are
        // drawn in the middle, and label the ends as drawn.
        v_lo -= 1.0;
        v_hi += 1.0;
        v_lo_label = computed_decimal(v_lo).map_or_else(|| "n/a".to_owned(), |d| axis_label(&d));
        v_hi_label = computed_decimal(v_hi).map_or_else(|| "n/a".to_owned(), |d| axis_label(&d));
    }
    let (v_lo_text, v_hi_text) = if flat {
        (computed_text(v_lo), computed_text(v_hi))
    } else {
        (dec_text(&lo.min_text), dec_text(&hi.max_text))
    };
    let labels: Vec<(String, bool)> = series
        .iter()
        .enumerate()
        .map(|(i, s)| series_label(vocab, s, i + 1))
        .collect();
    let x_lo = series.iter().map(|s| s.first).min().unwrap_or(0);
    let x_hi = series.iter().map(|s| s.end() - 1).max().unwrap_or(x_lo);

    // The histogram's bins, from the same range.
    let bins = bin_count(series.iter().map(|s| s.count).max().unwrap_or(1));
    let counts: Vec<Vec<u64>> = series
        .iter()
        .map(|s| {
            let mut c = vec![0u64; bins];
            for v in &s.values {
                if let Some(slot) = c.get_mut(bin_of(*v, v_lo, v_hi, bins)) {
                    *slot += 1;
                }
            }
            c
        })
        .collect();

    let drawn = match kind {
        Kind::Band | Kind::Bars => {
            let spec = BandSpec {
                series: series
                    .iter()
                    .zip(&labels)
                    .map(|(s, (label, _))| SeriesDraw {
                        label: label.clone(),
                        buckets: s.buckets.clone(),
                    })
                    .collect(),
                y_lo: v_lo,
                y_hi: v_hi,
                y_lo_label: v_lo_label,
                y_hi_label: v_hi_label,
                x_lo: if tw.is_some() { 0 } else { x_lo },
                x_hi: if tw.is_some() { MAX_BUCKETS - 1 } else { x_hi },
                x_axis: match &tw {
                    Some(w) => XAxis::Time {
                        lo_label: format!("-{} s", w.last_s),
                        hi_label: "0 s".to_owned(),
                    },
                    None => XAxis::Position,
                },
            };
            if kind == Kind::Band {
                chart::draw_band(&spec)
            } else {
                chart::draw_bars(&spec)
            }
        }
        Kind::Histogram => chart::draw_histogram(&HistSpec {
            series: labels
                .iter()
                .zip(&counts)
                .map(|((label, _), c)| HistDraw {
                    label: label.clone(),
                    counts: c.clone(),
                })
                .collect(),
            v_lo,
            v_hi,
            v_lo_label,
            v_hi_label,
        }),
    };
    let png = match drawn.and_then(|c| c.to_png()) {
        Ok(p) => p,
        Err(e) => return chart_failure(e),
    };

    // The budget: every bucketed value is charged, per source, before the
    // result is built and the latch is told.
    let mut wants: BTreeMap<String, u64> = BTreeMap::new();
    for s in &series {
        let values = match kind {
            Kind::Band | Kind::Bars => s.buckets.len(),
            Kind::Histogram => bins,
        };
        let w = wants.entry(s.source.clone()).or_default();
        *w = w.saturating_add(u64::try_from(values).unwrap_or(u64::MAX));
    }
    let wants: Vec<(String, u64)> = wants.into_iter().collect();
    if let Err(spent) = budget.try_charge(now, &wants) {
        let short: Vec<String> = spent
            .short
            .iter()
            .map(|(src, want, left)| {
                format!("{} needs {want}, {left} left", source_name(vocab, src))
            })
            .collect();
        return fail(
            "bucket_budget_spent",
            &format!(
                "this chart's bucketed values (one per bucket or bin of each series) would go past the {BUCKET_BUDGET_PER_SOURCE_PER_HOUR} a source may have in a rolling hour ({}); nothing was charged. Enough is back at {}, as the oldest charges leave the hour. Ways on: session_query gives statistics with no buckets and is never budgeted; look comes in phase D",
                short.join("; "),
                spent.refills_at.to_rfc3339(),
            ),
        );
    }
    let mut left: Vec<(u64, String)> = wants
        .iter()
        .map(|(src, _)| (budget.left(src, now), source_name(vocab, src)))
        .collect();
    left.sort();

    // The text half.
    let mut env = Envelope::default();
    let what = match kind {
        Kind::Band => "drawn as bands (per bucket a bar from the lowest to the highest value, with a mark at the mean)".to_owned(),
        Kind::Bars => "drawn as bars (per bucket a bar from the baseline to the mean)".to_owned(),
        Kind::Histogram => format!(
            "drawn as a histogram (per value bin a bar as tall as the number of readings in it, one bar per series side by side), {bins} bin(s)"
        ),
    };
    let picked = match &tw {
        Some(w) => format!(
            "readings received in the {} s up to the newest reading of the handles named",
            w.last_s
        ),
        None => format!("readings {x_lo}..{}", x_hi + 1),
    };
    env.host(format!(
        "chart: {} series {what}, {picked} from {} handle(s); one {WIDTH}x{HEIGHT} PNG ({} bytes) comes with this text",
        series.len(),
        a.from_handles.len(),
        png.len(),
    ));
    env.host(format!(
        "budget: bucketed values left this hour after this chart (of {BUCKET_BUDGET_PER_SOURCE_PER_HOUR} per source), lowest first: {}",
        left.iter()
            .map(|(n, src)| format!("{src} {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    // The axes and the series lines carry the instruments' values: the latch
    // hears of them first (#411).
    let x_text = match &tw {
        Some(w) => format!(
            "x is receive time ({TIME_CAPTION}), -{} s at the left to 0 s at the right, in {MAX_BUCKETS} buckets of {} s each (a bucket with no reading is left empty)",
            w.last_s,
            computed_text(w.width as f64 / 1e9),
        ),
        None => format!(
            "x is reading position {x_lo} to {x_hi}, bucketed (at most {MAX_BUCKETS} buckets per series)"
        ),
    };
    let axes = match kind {
        Kind::Band | Kind::Bars => format!(
            "axes: {x_text}; y is the value, one axis shared by every series, {v_lo_text} at the bottom to {v_hi_text} at the top{}",
            if kind == Kind::Bars {
                format!(
                    "; bars start at {}",
                    computed_text(bars_baseline(v_lo, v_hi))
                )
            } else {
                String::new()
            }
        ),
        Kind::Histogram => {
            let top = counts.iter().flatten().copied().max().unwrap_or(0).max(1);
            format!(
                "axes: x is the value, {v_lo_text} at the left to {v_hi_text} at the right, in {bins} equal bin(s) of width {} (the highest value counts in the last bin); y is the number of readings in a bin, 0 at the bottom to {top} at the top",
                computed_text((v_hi - v_lo) / bins as f64),
            )
        }
    };
    env.claim(&mut *latch, Origin::Device, axes);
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
        let (where_, per) = if tw.is_some() {
            ("in the window".to_owned(), "second")
        } else {
            (
                format!("at positions {}..{}", s.first, s.end()),
                "reading position",
            )
        };
        let mut line = format!(
            "series {} ({}), drawn as {label}: {}, source {source}, quantity {quantity}, unit {}, {} reading(s) {where_}, min {}, max {}, mean {}, slope {}, ",
            i + 1,
            COLOUR_WORDS.get(i).copied().unwrap_or("unnamed"),
            s.handle,
            unit_text(vocab, s.unit.as_ref()),
            s.count,
            dec_text(&s.min_text),
            dec_text(&s.max_text),
            computed_text(s.mean),
            s.slope.map_or_else(
                || "undefined (the readings share one receive time)".to_owned(),
                |v| format!("{} per {per}", computed_text(v)),
            ),
        );
        match kind {
            Kind::Band | Kind::Bars => line.push_str(&format!("{} bucket(s)", s.buckets.len())),
            Kind::Histogram => {
                let c: Vec<String> = counts
                    .get(i)
                    .map(|c| c.iter().map(u64::to_string).collect())
                    .unwrap_or_default();
                line.push_str(&format!("readings per bin, lowest first: {}", c.join(" ")));
            }
        }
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
    use serde_json::json;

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

    fn fact(t_s: i64, value: &str) -> Fact {
        Fact {
            source: "dmm1/main".to_owned(),
            quantity: "voltage".to_owned(),
            unit: None,
            value: sawbones_reading::DecimalValue::parse(value).unwrap(),
            trust: sawbones_reading::Trust::Measured,
            received_at: sawbones_reading::UtcNanos::from_unix_nanos(t_s * 1_000_000_000),
        }
    }

    fn vocab() -> Vocab {
        use sawbones_mcp::sterile::Vocabulary;
        Vocab {
            names: Vocabulary::new(),
            channels: Vocabulary::new(),
            quantities: Vocabulary::new(),
            units: Vocabulary::new(),
        }
    }

    /// Runs the tool on `channels` served as one handle, rd-1.
    fn chart(channels: &[Vec<Fact>], args: Value) -> (String, bool, bool) {
        let mut resolve =
            |_h: Handle| -> Result<Vec<Vec<Fact>>, &'static str> { Ok(channels.to_vec()) };
        let mut latch = crate::latch::HostLatch::default();
        let mut budget = crate::budget::BucketBudget::new();
        let now = sawbones_reading::UtcNanos::from_unix_nanos(0);
        let r = run(&mut resolve, &vocab(), &mut latch, &mut budget, now, args)
            .render_result(&latch, "render");
        (r.text, r.is_error, r.image.is_some())
    }

    #[test]
    fn a_time_window_counts_back_from_the_newest_reading_in_fixed_buckets() {
        // last_s 64: buckets of exactly one second; the window is
        // [end - 64 s, end], the newest instant in the last bucket.
        let w = TimeWindow::new(64, 1_000 * 1_000_000_000);
        assert_eq!(w.width, 1_000_000_000);
        assert_eq!(w.start, 936 * 1_000_000_000);
        assert!(w.holds(w.start) && w.holds(w.end));
        assert!(!w.holds(w.start - 1) && !w.holds(w.end + 1));
        assert_eq!(w.bucket_of(w.start), 0);
        assert_eq!(w.bucket_of(w.start + w.width - 1), 0);
        assert_eq!(w.bucket_of(w.start + w.width), 1);
        assert_eq!(w.bucket_of(w.end), MAX_BUCKETS - 1);
        // A span that does not divide evenly still fits in 64 buckets.
        let odd = TimeWindow::new(1, 5);
        assert_eq!(odd.width, 15_625_000);
        assert_eq!(odd.bucket_of(odd.end), MAX_BUCKETS - 1);
        let week = TimeWindow::new(MAX_WINDOW_S, i64::MAX);
        assert_eq!(week.bucket_of(week.end), MAX_BUCKETS - 1);
        assert_eq!(week.bucket_of(week.start), 0);
        // Near the start of time the window saturates, never wraps.
        let early = TimeWindow::new(10, 0);
        assert!(early.start < 0 && early.holds(0));
    }

    #[test]
    fn time_buckets_leave_gaps_and_hold_min_mean_max() {
        let w = TimeWindow::new(64, 64 * 1_000_000_000);
        let s = 1_000_000_000;
        let pts = [(0, 1.0), (s / 2, 3.0), (10 * s, 5.0), (64 * s, 7.0)];
        let b = time_buckets(&pts, &w);
        assert_eq!(b.len(), 3);
        assert_eq!((b[0].first, b[0].end), (0, 1));
        assert_eq!((b[0].min, b[0].mean, b[0].max), (1.0, 2.0, 3.0));
        assert_eq!(b[1].first, 10);
        assert_eq!(b[2].first, MAX_BUCKETS - 1);
        assert_eq!(b[2].mean, 7.0);
    }

    #[test]
    fn the_slope_over_time_is_per_second() {
        let s = 1_000_000_000;
        assert_eq!(slope_per_second(&[]), None);
        assert_eq!(slope_per_second(&[(s, 2.0)]), None);
        assert_eq!(slope_per_second(&[(s, 2.0), (s, 4.0)]), None);
        assert_eq!(slope_per_second(&[(s, 2.0), (2 * s, 2.0)]), Some(0.0));
        // Uneven spacing: the slope follows time, not position.
        let pts = [(0, 0.0), (s, 2.0), (5 * s, 10.0)];
        assert!((slope_per_second(&pts).unwrap() - 2.0).abs() < 1e-12);
    }

    /// #472: readings that all share one receive time have no slope; the
    /// legend says undefined rather than showing a flat `0 per second`.
    #[test]
    fn regression_472_a_slope_with_one_receive_time_is_undefined() {
        let same = vec![fact(5, "1"), fact(5, "3")];
        let (text, is_error, _) = chart(
            std::slice::from_ref(&same),
            json!({ "from_handles": ["rd-1"], "window": { "last_s": 10 } }),
        );
        assert!(!is_error, "{text}");
        assert!(
            text.contains("slope undefined (the readings share one receive time)"),
            "{text}"
        );
        assert!(!text.contains("0 per second"), "{text}");
        let flat = vec![fact(5, "2"), fact(6, "2")];
        let (text, _, _) = chart(
            std::slice::from_ref(&flat),
            json!({ "from_handles": ["rd-1"], "window": { "last_s": 10 } }),
        );
        assert!(text.contains("slope 0 per second"), "{text}");
    }

    #[test]
    fn regression_434_render_buckets_by_time_over_a_window() {
        // Readings at 0, 1 and 2 s, then 100 to 103 s: a 10 s window holds
        // only the last four, whatever their positions.
        let mut readings: Vec<Fact> = (0..3).map(|t| fact(t, "1")).collect();
        readings.extend((100..104).map(|t| fact(t, &format!("{}", t - 98))));
        let (text, is_error, image) = chart(
            std::slice::from_ref(&readings),
            json!({ "from_handles": ["rd-1"], "window": { "last_s": 10 } }),
        );
        assert!(!is_error, "{text}");
        assert!(image);
        for want in [
            "readings received in the 10 s up to the newest reading",
            "x is receive time (seconds before the newest reading), -10 s at the left to 0 s at the right, in 64 buckets of 0.15625 s each",
            "4 reading(s) in the window",
            "min 2, max 5, mean 3.5, slope 1 per second",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        // Bars and histogram take the same window.
        for kind in ["bars", "histogram"] {
            let (text, is_error, _) = chart(
                std::slice::from_ref(&readings),
                json!({ "from_handles": ["rd-1"], "window": { "last_s": 10 }, "kind": kind }),
            );
            assert!(!is_error, "{text}");
            assert!(text.contains("4 reading(s) in the window"), "{text}");
        }
        // Without a window the chart is still over reading positions.
        let (text, _, _) = chart(
            std::slice::from_ref(&readings),
            json!({ "from_handles": ["rd-1"] }),
        );
        assert!(text.contains("x is reading position 0 to 6"), "{text}");
        assert!(text.contains("per reading position"), "{text}");
        // A window and from/to together, a zero or too-long window, and an
        // unknown window field are refused, with nothing drawn.
        for bad in [
            json!({ "from_handles": ["rd-1"], "window": { "last_s": 10 }, "from": 0 }),
            json!({ "from_handles": ["rd-1"], "window": { "last_s": 0 } }),
            json!({ "from_handles": ["rd-1"], "window": { "last_s": MAX_WINDOW_S + 1 } }),
            json!({ "from_handles": ["rd-1"], "window": { "last_s": 5, "first_s": 1 } }),
        ] {
            let (text, is_error, image) = chart(std::slice::from_ref(&readings), bad);
            assert!(is_error && !image, "{text}");
            assert!(text.contains("render: invalid_arguments: "), "{text}");
        }
    }

    #[test]
    fn regression_408_min_and_max_use_exact_decimal_comparison() {
        assert!(cmp_text("9007199254740993", "9007199254740992").is_gt());
        assert_eq!(
            "9007199254740993"
                .parse::<f64>()
                .unwrap()
                .partial_cmp(&"9007199254740992".parse::<f64>().unwrap()),
            Some(Ordering::Equal)
        );
        assert!(cmp_text("1e3", "999.9").is_gt());
        assert!(cmp_text("-0.5", "0").is_lt());
        assert!(cmp_text("5.0", "5").is_eq());
    }
}
