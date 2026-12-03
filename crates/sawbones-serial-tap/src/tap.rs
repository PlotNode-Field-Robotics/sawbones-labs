//! The capture loop: a [`ListenLink`] in, a [`CaptureWriter`] out.

use std::io::Write;
use std::time::Duration;

use sawbones_instrument::{
    provenance, Clock, Health, HealthCounters, Identity, Instrument, InstrumentError,
    InstrumentKind, ListenLink,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, TimestampQuality, Transport, UnitBasis, UtcNanos,
};
use serde::Serialize;

use crate::capture::{CaptureError, CaptureWriter, Chunk};
use crate::scan::{FrameScanner, Protocols, ScanEvent};

/// Bounds and names for a [`Tap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapConfig {
    /// Our name for the tap; the first segment of its observations'
    /// `source_id`.
    pub instrument_id: Ident,
    /// Where the operator pointed it, for provenance: the port and its
    /// settings, for example `/dev/ttyUSB0@9600-8N1`. Never credentials.
    pub endpoint: String,
    /// Stop once this much time has passed since the first read, by the
    /// injected clock.
    pub max_duration: Duration,
    /// Stop once this many bytes have been captured. The last chunk is cut
    /// short to land exactly on the cap.
    pub max_bytes: u64,
    /// Stop after this many reads, however few bytes arrived. A backstop
    /// for a clock that does not move.
    pub max_reads: u64,
    /// How long one read may wait.
    pub read_timeout: Duration,
    /// Largest single read. Also capped by the writer's chunk limit.
    pub read_buf_bytes: usize,
    /// Framings counted live for the `frames` counter.
    pub protocols: Protocols,
}

impl TapConfig {
    /// A config with the given name and endpoint and the default bounds:
    /// ten minutes, 1 MiB, one million reads, 100 ms reads of up to 4 KiB.
    pub fn new(instrument_id: Ident, endpoint: impl Into<String>) -> Self {
        Self {
            instrument_id,
            endpoint: endpoint.into(),
            max_duration: Duration::from_secs(600),
            max_bytes: 1024 * 1024,
            max_reads: 1_000_000,
            read_timeout: Duration::from_millis(100),
            read_buf_bytes: 4096,
            protocols: Protocols::ALL,
        }
    }
}

/// Why a capture run stopped normally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// [`TapConfig::max_duration`] passed.
    Duration,
    /// [`TapConfig::max_bytes`] reached.
    ByteCap,
    /// [`TapConfig::max_reads`] reached.
    ReadCap,
}

/// Why a capture run failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TapError {
    /// The link failed. Bytes captured before it are already written.
    #[error("link error: {0:?}")]
    Link(std::io::ErrorKind),
    /// The writer refused a chunk or could not write it.
    #[error("capture write failed: {0}")]
    Write(CaptureError),
}

/// The tap's running counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct TapCounters {
    /// Reads made.
    pub reads: u64,
    /// Reads that returned nothing before the timeout.
    pub idle_reads: u64,
    /// Chunks written.
    pub chunks: u64,
    /// Bytes written.
    pub bytes: u64,
    /// CRC-valid frames seen so far (frames still incomplete are not
    /// counted until they complete).
    pub frames: u64,
}

/// A listen-only capture of a serial line.
///
/// Built only on [`ListenLink`], which has no write method: a `Tap` has no
/// way to transmit. Something that can only write cannot be made into one:
///
/// ```compile_fail
/// use sawbones_instrument::ManualClock;
/// use sawbones_reading::{Ident, UtcNanos};
/// use sawbones_serial_tap::{CaptureHeader, CaptureWriter, Limits, LineSettings, Tap, TapConfig};
///
/// struct WriteOnly;
/// impl std::io::Write for WriteOnly {
///     fn write(&mut self, b: &[u8]) -> std::io::Result<usize> { Ok(b.len()) }
///     fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
/// }
///
/// let header = CaptureHeader {
///     label: Ident::new("synthetic-doc").unwrap(),
///     line_settings: LineSettings::common_9600_8n1(),
///     clock_uncertainty_ns: 0,
/// };
/// let writer = CaptureWriter::new(Vec::new(), header, Limits::DEFAULT).unwrap();
/// let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
/// let config = TapConfig::new(Ident::new("tap").unwrap(), "test");
/// // error: `WriteOnly` does not implement `ListenLink`.
/// let _tap = Tap::new(WriteOnly, writer, clock, config);
/// ```
///
/// The same set-up with a [`ListenLink`] compiles:
///
/// ```
/// use sawbones_instrument::{ManualClock, ScriptedLink};
/// use sawbones_reading::{Ident, UtcNanos};
/// use sawbones_serial_tap::{CaptureHeader, CaptureWriter, Limits, LineSettings, Tap, TapConfig};
///
/// let header = CaptureHeader {
///     label: Ident::new("synthetic-doc").unwrap(),
///     line_settings: LineSettings::common_9600_8n1(),
///     clock_uncertainty_ns: 0,
/// };
/// let writer = CaptureWriter::new(Vec::new(), header, Limits::DEFAULT).unwrap();
/// let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
/// let config = TapConfig::new(Ident::new("tap").unwrap(), "test");
/// let _tap = Tap::new(ScriptedLink::new([]), writer, clock, config);
/// ```
#[derive(Debug)]
pub struct Tap<L: ListenLink, W: Write, C: Clock> {
    link: L,
    writer: CaptureWriter<W>,
    clock: C,
    config: TapConfig,
    clock_uncertainty_ns: u64,
    started_at: Option<UtcNanos>,
    counters: TapCounters,
    scanner: FrameScanner,
    events: Vec<ScanEvent>,
    health: HealthCounters,
    stopped: Option<StopReason>,
    write_failed: Option<CaptureError>,
    buf: Vec<u8>,
}

impl<L: ListenLink, W: Write, C: Clock> Tap<L, W, C> {
    /// A tap reading `link` into `writer`, timed by `clock`.
    pub fn new(link: L, writer: CaptureWriter<W>, clock: C, config: TapConfig) -> Self {
        let clock_uncertainty_ns = writer.header().clock_uncertainty_ns;
        // Never read more than the writer will take as one chunk.
        let buf_len = config
            .read_buf_bytes
            .min(writer.limits().max_chunk_bytes)
            .max(1);
        let protocols = config.protocols;
        Self {
            link,
            writer,
            clock,
            config,
            clock_uncertainty_ns,
            started_at: None,
            counters: TapCounters::default(),
            scanner: FrameScanner::new(protocols),
            events: Vec::new(),
            health: HealthCounters::new(),
            stopped: None,
            write_failed: None,
            buf: vec![0; buf_len],
        }
    }

    /// The running counts.
    pub fn counters(&self) -> TapCounters {
        self.counters
    }

    /// Why the tap stopped, once it has.
    pub fn stopped(&self) -> Option<StopReason> {
        self.stopped
    }

    /// Checks the bounds; `Some` if the tap must stop now.
    fn bound_reached(&mut self, now: UtcNanos) -> Option<StopReason> {
        let started = *self.started_at.get_or_insert(now);
        let elapsed = u128::try_from(now.nanos_since(started)).unwrap_or(0);
        if self.counters.bytes >= self.config.max_bytes {
            Some(StopReason::ByteCap)
        } else if elapsed >= self.config.max_duration.as_nanos() {
            Some(StopReason::Duration)
        } else if self.counters.reads >= self.config.max_reads {
            Some(StopReason::ReadCap)
        } else {
            None
        }
    }

    /// Makes one read and records what it returned. `Ok(Some(reason))`
    /// once the tap has stopped; further calls do nothing.
    ///
    /// A write failure is final: bytes would otherwise go missing from the
    /// middle of the capture without a trace, so every later call returns
    /// the same error. A link error is not latched; the host decides
    /// whether to go on.
    pub fn step(&mut self) -> Result<Option<StopReason>, TapError> {
        if let Some(e) = self.write_failed {
            return Err(TapError::Write(e));
        }
        if let Some(r) = self.stopped {
            return Ok(Some(r));
        }
        let now = self.clock.now();
        if let Some(r) = self.bound_reached(now) {
            self.stopped = Some(r);
            return Ok(Some(r));
        }
        let remaining = self.config.max_bytes - self.counters.bytes;
        let max_chunk = self
            .buf
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        self.counters.reads += 1;
        let read = self
            .link
            .read(&mut self.buf[..max_chunk], self.config.read_timeout);
        let at = self.clock.now();
        let n = match read {
            Ok(n) => n.min(max_chunk),
            Err(e) => {
                self.health
                    .record_error(&InstrumentError::Io(format!("{:?}", e.kind())));
                return Err(TapError::Link(e.kind()));
            }
        };
        self.health.record_ok(at);
        if n == 0 {
            self.counters.idle_reads += 1;
            return Ok(None);
        }
        let chunk = Chunk {
            received_at: at,
            bytes: self.buf[..n].to_vec(),
        };
        if let Err(e) = self.writer.write_chunk(&chunk) {
            self.write_failed = Some(e);
            return Err(TapError::Write(e));
        }
        self.counters.chunks += 1;
        self.counters.bytes += n as u64;
        self.scanner.push(&chunk.bytes, &mut self.events);
        self.count_frames();
        Ok(None)
    }

    fn count_frames(&mut self) {
        for e in self.events.drain(..) {
            if let ScanEvent::Frame(_) = e {
                self.counters.frames += 1;
            }
        }
    }

    /// Reads until a bound is reached or the link fails.
    pub fn run(&mut self) -> Result<StopReason, TapError> {
        loop {
            if let Some(r) = self.step()? {
                return Ok(r);
            }
        }
    }

    /// Ends the capture: settles the frame counter and returns the flushed
    /// writer's inner value.
    pub fn finish(mut self) -> Result<(W, TapCounters), TapError> {
        self.scanner.finish(&mut self.events);
        self.count_frames();
        let counters = self.counters;
        let out = self.writer.finish().map_err(TapError::Write)?;
        Ok((out, counters))
    }

    fn observation(&self, quantity: &str, value: u64, at: UtcNanos) -> Option<Observation> {
        Some(Observation {
            source_id: Ident::new(&format!("{}/capture", self.config.instrument_id)).ok()?,
            quantity: Ident::new(quantity).ok()?,
            value: DecimalValue::parse(&value.to_string()).ok()?,
            // Counts have no unit.
            unit: None,
            unit_basis: UnitBasis::Unknown,
            received_at: at,
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: self.clock_uncertainty_ns,
            },
            // A listen-only capture sends no request: the address is empty,
            // and the counts are ours, not the device's, so no raw bytes.
            provenance: provenance(Transport::Serial, &self.config.endpoint, "", b""),
        })
    }
}

impl<L: ListenLink, W: Write, C: Clock> Instrument for Tap<L, W, C> {
    fn id(&self) -> &Ident {
        &self.config.instrument_id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::SerialTap
    }

    /// A tap cannot ask the line who is on it: claimed identity is `None`.
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        Ok(Identity {
            instrument_id: self.config.instrument_id.clone(),
            kind: InstrumentKind::SerialTap,
            endpoint: self.config.endpoint.clone(),
            claimed: None,
            model: None,
            serial: None,
            firmware: None,
        })
    }

    /// Makes one read (unless the tap has stopped) and returns the
    /// counters: `bytes_captured`, `chunks_captured`, `frames_crc_ok`. Never
    /// any decoded value.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        match self.step() {
            Ok(_) => {}
            Err(TapError::Link(kind)) => return Err(InstrumentError::Io(format!("{kind:?}"))),
            Err(TapError::Write(e)) => {
                return Err(InstrumentError::Io(format!("capture write: {e}")))
            }
        }
        let at = self.clock.now();
        let c = self.counters;
        Ok([
            ("bytes_captured", c.bytes),
            ("chunks_captured", c.chunks),
            ("frames_crc_ok", c.frames),
        ]
        .into_iter()
        .filter_map(|(q, v)| self.observation(q, v, at))
        .collect())
    }

    fn health(&self) -> Health {
        self.health.health()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Capture, CaptureErrorKind, CaptureHeader, Limits};
    use crate::line::LineSettings;
    use crate::synthetic;
    use sawbones_instrument::{HealthState, ManualClock, ScriptedLink, Step};
    use std::io;

    const MS: i64 = 1_000_000;

    /// A link that moves the clock forward by `per_read` on every read, as
    /// a real blocking read would.
    struct TimedLink {
        inner: ScriptedLink,
        clock: ManualClock,
        per_read: i64,
    }

    impl ListenLink for TimedLink {
        fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
            self.clock.advance_nanos(self.per_read);
            self.inner.read(buf, timeout)
        }
    }

    fn header() -> CaptureHeader {
        CaptureHeader {
            label: Ident::new("synthetic-tap").unwrap(),
            line_settings: LineSettings::common_9600_8n1(),
            clock_uncertainty_ns: 20 * MS as u64,
        }
    }

    fn tap(
        steps: Vec<Step>,
        config: impl FnOnce(&mut TapConfig),
    ) -> Tap<TimedLink, Vec<u8>, ManualClock> {
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_000 * MS));
        let link = TimedLink {
            inner: ScriptedLink::new(steps),
            clock: clock.clone(),
            per_read: 100 * MS,
        };
        let mut c = TapConfig::new(Ident::new("eg4_tap").unwrap(), "/dev/ttyUSB0@9600-8N1");
        config(&mut c);
        let w = CaptureWriter::new(Vec::new(), header(), Limits::DEFAULT).unwrap();
        Tap::new(link, w, clock, c)
    }

    fn written(t: Tap<TimedLink, Vec<u8>, ManualClock>) -> (Capture, TapCounters) {
        let (out, counters) = t.finish().unwrap();
        (
            Capture::read_jsonl(&out[..], Limits::DEFAULT).unwrap(),
            counters,
        )
    }

    #[test]
    fn stops_on_duration_and_writes_what_it_heard() {
        let req = synthetic::rtu_read_request(1, 3, 201, 2);
        let resp = synthetic::rtu_read_response(1, 3, &[1, 2]);
        let mut t = tap(
            vec![
                Step::Reply(req.clone()),
                Step::Silence,
                Step::Reply(resp[..4].to_vec()),
                Step::Reply(resp[4..].to_vec()),
            ],
            |c| c.max_duration = Duration::from_millis(1_000),
        );
        assert_eq!(t.run().unwrap(), StopReason::Duration);
        assert_eq!(t.stopped(), Some(StopReason::Duration));
        // Ten 100 ms reads fit in one second.
        let c = t.counters();
        assert_eq!(
            (c.reads, c.idle_reads, c.chunks, c.bytes, c.frames),
            (10, 7, 3, 17, 2)
        );
        assert_eq!(t.step().unwrap(), Some(StopReason::Duration));
        assert_eq!(t.counters().reads, 10);
        let (cap, counters) = written(t);
        assert_eq!(counters.frames, 2);
        assert_eq!(cap.chunks.len(), 3);
        assert_eq!(cap.chunks[0].received_at.as_unix_nanos(), 1_100 * MS);
        assert_eq!(cap.chunks[2].received_at.as_unix_nanos(), 1_400 * MS);
        let mut all = req;
        all.extend(resp);
        assert_eq!(cap.bytes(), all);
        assert_eq!(cap.header, header());
    }

    #[test]
    fn stops_exactly_at_the_byte_cap() {
        let mut t = tap(
            vec![Step::Reply(vec![0xaa; 10]), Step::Reply(vec![0xbb; 10])],
            |c| {
                c.max_bytes = 15;
                c.read_buf_bytes = 8;
            },
        );
        assert_eq!(t.run().unwrap(), StopReason::ByteCap);
        let (cap, c) = written(t);
        assert_eq!(c.bytes, 15);
        let sizes: Vec<_> = cap.chunks.iter().map(|c| c.bytes.len()).collect();
        assert_eq!(sizes, [8, 2, 5]);
        assert_eq!(cap.total_bytes(), 15);
    }

    #[test]
    fn reads_never_exceed_the_writers_chunk_limit() {
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
        let limits = Limits {
            max_chunk_bytes: 3,
            ..Limits::DEFAULT
        };
        let w = CaptureWriter::new(Vec::new(), header(), limits).unwrap();
        let mut c = TapConfig::new(Ident::new("tap").unwrap(), "test");
        c.max_reads = 3;
        let mut t = Tap::new(ScriptedLink::new([Step::Reply(vec![9; 7])]), w, clock, c);
        assert_eq!(t.run().unwrap(), StopReason::ReadCap);
        let (out, counters) = t.finish().unwrap();
        assert_eq!((counters.chunks, counters.bytes), (3, 7));
        let cap = Capture::read_jsonl(&out[..], limits).unwrap();
        let sizes: Vec<_> = cap.chunks.iter().map(|c| c.bytes.len()).collect();
        assert_eq!(sizes, [3, 3, 1]);
    }

    #[test]
    fn stops_on_the_read_cap_when_the_clock_does_not_move() {
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
        let mut c = TapConfig::new(Ident::new("tap").unwrap(), "test");
        c.max_reads = 5;
        let w = CaptureWriter::new(Vec::new(), header(), Limits::DEFAULT).unwrap();
        let mut t = Tap::new(ScriptedLink::new([]), w, clock, c);
        assert_eq!(t.run().unwrap(), StopReason::ReadCap);
        assert_eq!(t.counters().reads, 5);
        assert_eq!(t.counters().idle_reads, 5);
    }

    #[test]
    fn a_link_error_stops_the_run_and_keeps_what_was_captured() {
        let mut t = tap(
            vec![
                Step::Reply(vec![1, 2, 3]),
                Step::Fail(io::ErrorKind::BrokenPipe),
            ],
            |_| {},
        );
        assert_eq!(t.run(), Err(TapError::Link(io::ErrorKind::BrokenPipe)));
        let h = t.health();
        assert_eq!(
            (h.link_errors, h.consecutive_failures, h.state),
            (1, 1, HealthState::Degraded)
        );
        let (cap, _) = written(t);
        assert_eq!(cap.bytes(), [1, 2, 3]);
    }

    #[test]
    fn a_writer_refusal_stops_the_run() {
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
        let limits = Limits {
            max_chunks: 1,
            ..Limits::DEFAULT
        };
        let w = CaptureWriter::new(Vec::new(), header(), limits).unwrap();
        let link = ScriptedLink::new([Step::Reply(vec![1]), Step::Reply(vec![2])]);
        let mut t = Tap::new(
            link,
            w,
            clock,
            TapConfig::new(Ident::new("tap").unwrap(), "test"),
        );
        match t.run() {
            Err(TapError::Write(e)) => assert_eq!(e.kind, CaptureErrorKind::TooManyChunks),
            other => panic!("{other:?}"),
        }
        assert_eq!(t.counters().chunks, 1);
        assert!(matches!(t.poll(), Err(InstrumentError::Io(_))));
        assert!(matches!(t.step(), Err(TapError::Write(_))));
        assert_eq!(t.counters().reads, 2);
    }

    #[test]
    fn a_clock_that_steps_back_is_refused_by_the_writer() {
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_000));
        struct Rewind(ManualClock, u8);
        impl ListenLink for Rewind {
            fn read(&mut self, buf: &mut [u8], _: Duration) -> io::Result<usize> {
                self.1 += 1;
                if self.1 == 2 {
                    self.0.set(UtcNanos::from_unix_nanos(500));
                }
                buf[0] = self.1;
                Ok(1)
            }
        }
        let w = CaptureWriter::new(Vec::new(), header(), Limits::DEFAULT).unwrap();
        let mut t = Tap::new(
            Rewind(clock.clone(), 0),
            w,
            clock,
            TapConfig::new(Ident::new("tap").unwrap(), "t"),
        );
        match t.run() {
            Err(TapError::Write(e)) => assert_eq!(e.kind, CaptureErrorKind::TimeWentBackwards),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn poll_reports_counters_only_with_the_tap_as_source() {
        let req = synthetic::rtu_read_request(1, 3, 201, 2);
        let mut t = tap(vec![Step::Reply(req)], |_| {});
        let id = t.identify().unwrap();
        assert_eq!(id.kind, InstrumentKind::SerialTap);
        assert_eq!(t.kind(), InstrumentKind::SerialTap);
        assert_eq!(t.id().as_str(), "eg4_tap");
        assert!(id.claimed.is_none() && id.model.is_none() && id.serial.is_none());
        assert_eq!(id.endpoint, "/dev/ttyUSB0@9600-8N1");
        assert_eq!(t.health().state, HealthState::Absent);
        let obs = t.poll().unwrap();
        assert_eq!(t.health().state, HealthState::Ok);
        let got: Vec<_> = obs
            .iter()
            .map(|o| (o.source_id.as_str(), o.quantity.as_str(), o.value.text()))
            .collect();
        assert_eq!(
            got,
            [
                ("eg4_tap/capture", "bytes_captured", "8"),
                ("eg4_tap/capture", "chunks_captured", "1"),
                ("eg4_tap/capture", "frames_crc_ok", "1"),
            ]
        );
        let o = &obs[0];
        assert_eq!(o.unit, None);
        assert_eq!(o.provenance.transport, Transport::Serial);
        assert!(o.provenance.topic.is_empty() && o.provenance.raw_payload.is_empty());
        assert_eq!(
            o.timestamp_quality,
            TimestampQuality::HostReceive {
                uncertainty_ns: 20 * MS as u64
            }
        );
        assert_eq!(o.received_at.as_unix_nanos(), 1_100 * MS);
        // A silent poll still answers with the same counts.
        let again = t.poll().unwrap();
        assert_eq!(again[0].value.text(), "8");
        // The observation JSON carries no trust tier.
        let v = serde_json::to_value(o).unwrap();
        assert!(v.get("trust").is_none());
    }

    #[test]
    fn poll_maps_a_link_error() {
        let mut t = tap(vec![Step::Fail(io::ErrorKind::TimedOut)], |_| {});
        assert!(matches!(t.poll(), Err(InstrumentError::Io(_))));
        assert_eq!(t.health().link_errors, 1);
    }

    #[test]
    fn finish_counts_frames_completed_only_at_the_end() {
        // A frame whose wait settles only at finish is not counted, and
        // one that was complete is.
        let req = synthetic::rtu_read_request(1, 3, 201, 2);
        let mut t = tap(vec![Step::Reply(req), Step::Reply(vec![0x01])], |c| {
            c.max_duration = Duration::from_millis(250);
        });
        t.run().unwrap();
        assert_eq!(t.counters().frames, 1);
        let (_, c) = t.finish().unwrap();
        assert_eq!(c.frames, 1);
    }
}
