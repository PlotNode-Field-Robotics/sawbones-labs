//! The reader: [`Xdm1241`] speaks to the meter over a [`Link`] it is given.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use sawbones_instrument::{
    provenance, Clock, ConfigChange, ConfigEffect, ConfigOutcome, Configurable, Health,
    HealthCounters, Identity, Instrument, InstrumentError, InstrumentKind, Link,
    RAW_TEXT_MAX_BYTES,
};
use sawbones_reading::{
    Ident, Observation, TimestampQuality, Transport, Unit, UnitBasis, UtcNanos, WorldText,
};

use crate::protocol::{
    is_known_range, parse_ack, parse_auto, parse_function, parse_idn, parse_measurement,
    parse_range, parse_rate, Function, Measurement, ParseError, Rate, MAX_LINE_BYTES,
};

/// The query that asks who the meter is.
pub const CMD_IDN: &[u8] = b"*IDN?";
/// The query for the main display's function.
pub const CMD_FUNC: &[u8] = b"FUNC?";
/// The query for the sub display's function (`NONe` when off).
pub const CMD_FUNC2: &[u8] = b"FUNC2?";
/// The query for the main display's reading.
pub const CMD_MEAS1: &[u8] = b"MEAS1?";
/// The query for the sub display's reading.
pub const CMD_MEAS2: &[u8] = b"MEAS2?";
/// The query for the main display's range.
pub const CMD_RANGE1: &[u8] = b"RANGE1?";
/// The query for whether auto-range is on.
pub const CMD_AUTO1: &[u8] = b"AUTO1?";
/// The query for the reading rate.
pub const CMD_RATE: &[u8] = b"RATE?";
/// The set command that turns auto-range on (manual spelling, **to
/// verify**).
pub const CMD_AUTO_ON: &[u8] = b"AUTO";

/// The line terminator sent after every command. The XDM1241 notes say
/// commands are sent with `\n`; replies end in `\n` or CR LF.
pub const TERMINATOR: u8 = b'\n';

/// Stray lines (a leftover `OK`, an empty line) skipped while waiting for a
/// reply before the reply is called malformed. Old firmware answers a set
/// command with `OK` three times
/// (<https://github.com/TheHWcave/OWON-XDM1041>), so two can be left over.
pub const MAX_STRAY_LINES: usize = 4;

/// Lines held between reads. Anything beyond is dropped as noise.
const MAX_QUEUED_LINES: usize = 8;

/// Reads made while draining stale bytes after a timeout or bad reply.
const MAX_DRAIN_READS: u32 = 8;

/// Timing and timestamp settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// How long one link read may wait.
    pub read_timeout: Duration,
    /// Empty reads in a row, each up to `read_timeout`, before a reply is a
    /// timeout. Counted, not timed: the reader never reads a clock to decide.
    pub max_empty_reads: u32,
    /// How long one read may wait while draining stale bytes after a
    /// failure.
    pub drain_timeout: Duration,
    /// The stated bound on the delay between the meter taking a reading and
    /// this host receiving it, for [`TimestampQuality::HostReceive`]. A
    /// stated figure, not a measured one.
    pub timestamp_uncertainty_ns: u64,
}

impl Default for Settings {
    /// 500 ms reads, four in a row (2 s, under the 3 s the XDM1241 notes
    /// recommend), 50 ms drain reads, and a 1 s timestamp bound (the slow
    /// rate is a few readings a second; **to verify**).
    fn default() -> Self {
        Self {
            read_timeout: Duration::from_millis(500),
            max_empty_reads: 4,
            drain_timeout: Duration::from_millis(50),
            timestamp_uncertainty_ns: 1_000_000_000,
        }
    }
}

/// What one display gave in the last poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelStatus {
    /// Not asked in the last poll (no poll yet, or the poll failed).
    NotRead,
    /// A value, returned as an observation.
    Value,
    /// The meter answered with its overload or open-circuit figure. No
    /// observation was made. The raw reply is kept.
    Overload(WorldText),
    /// The display is off (`NONe`).
    Off,
    /// The function changed while the poll ran (someone turned the dial), so
    /// the reading's unit is not known and no observation was made.
    FunctionChanged,
}

/// What the last poll saw, beyond the observations it returned. This is
/// where an overload shows: it never becomes a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollReport {
    /// The main display's function, if read.
    pub function: Option<Function>,
    /// The sub display's function, if it is on.
    pub secondary_function: Option<Function>,
    /// The main display.
    pub primary: ChannelStatus,
    /// The sub display.
    pub secondary: ChannelStatus,
}

impl PollReport {
    const fn empty() -> Self {
        Self {
            function: None,
            secondary_function: None,
            primary: ChannelStatus::NotRead,
            secondary: ChannelStatus::NotRead,
        }
    }

    /// Whether either display reported an overload.
    pub fn any_overload(&self) -> bool {
        matches!(self.primary, ChannelStatus::Overload(_))
            || matches!(self.secondary, ChannelStatus::Overload(_))
    }
}

/// One item from the receive side.
enum RxItem {
    Line(Vec<u8>),
    Oversized(Vec<u8>),
}

/// The read-only reader for an OWON XDM1241 (or XDM1041).
///
/// It never opens a device: the host hands it a [`Link`] already set to
/// 115200 8N1. It sends only the fixed commands in this crate (there is no
/// way to send free text), because some undocumented commands on this meter
/// family start a factory calibration
/// (<https://www.eevblog.com/forum/testgear/owon-xdm1041-the-unknown-multimeter/msg6278436/>).
pub struct Xdm1241<L: Link> {
    link: L,
    clock: Box<dyn Clock>,
    id: Ident,
    primary_source: Ident,
    secondary_source: Ident,
    endpoint: String,
    settings: Settings,
    health: HealthCounters,
    first_identity: Option<Identity>,
    identity_changed: bool,
    partial: Vec<u8>,
    discarding: bool,
    lines: VecDeque<RxItem>,
    resync: bool,
    last_poll: PollReport,
}

impl<L: Link> std::fmt::Debug for Xdm1241<L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Xdm1241")
            .field("id", &self.id)
            .field("endpoint", &self.endpoint)
            .field("health", &self.health.health())
            .finish_non_exhaustive()
    }
}

/// Builds `<id>/<channel>`, refusing an id too long to take the suffix.
fn source_id(id: &Ident, channel: &str) -> Result<Ident, InstrumentError> {
    Ident::new(&format!("{id}/{channel}"))
        .map_err(|_| InstrumentError::Unsupported("instrument id too long for a source id"))
}

fn link_error(e: &io::Error) -> InstrumentError {
    if e.kind() == io::ErrorKind::NotFound {
        InstrumentError::Absent("serial device not found".to_owned())
    } else {
        InstrumentError::Io(e.kind().to_string())
    }
}

fn malformed(raw: &[u8]) -> InstrumentError {
    InstrumentError::Malformed(WorldText::from_bytes_lossy(raw, RAW_TEXT_MAX_BYTES))
}

impl<L: Link> Xdm1241<L> {
    /// A reader over `link`, with default [`Settings`]. `endpoint` is
    /// operator configuration (the port and its line settings, for example
    /// `/dev/ttyUSB0@115200`) and must never hold credentials. Fails only if
    /// `id` is too long to carry the `/primary` and `/secondary` suffixes.
    pub fn new(
        link: L,
        clock: impl Clock + 'static,
        id: Ident,
        endpoint: impl Into<String>,
    ) -> Result<Self, InstrumentError> {
        Self::with_settings(link, clock, id, endpoint, Settings::default())
    }

    /// A reader with explicit [`Settings`].
    pub fn with_settings(
        link: L,
        clock: impl Clock + 'static,
        id: Ident,
        endpoint: impl Into<String>,
        settings: Settings,
    ) -> Result<Self, InstrumentError> {
        Ok(Self {
            primary_source: source_id(&id, "primary")?,
            secondary_source: source_id(&id, "secondary")?,
            link,
            clock: Box::new(clock),
            id,
            endpoint: endpoint.into(),
            settings,
            health: HealthCounters::new(),
            first_identity: None,
            identity_changed: false,
            partial: Vec::new(),
            discarding: false,
            lines: VecDeque::new(),
            resync: false,
            last_poll: PollReport::empty(),
        })
    }

    /// What the last poll saw, including any overload.
    pub fn last_poll(&self) -> &PollReport {
        &self.last_poll
    }

    /// The identity seen at the first successful [`Instrument::identify`].
    pub fn first_identity(&self) -> Option<&Identity> {
        self.first_identity.as_ref()
    }

    /// The link, for a test to inspect.
    pub fn link(&self) -> &L {
        &self.link
    }

    /// The link, for a test to change.
    pub fn link_mut(&mut self) -> &mut L {
        &mut self.link
    }

    fn waited_ms(&self) -> u64 {
        let one = u64::try_from(self.settings.read_timeout.as_millis()).unwrap_or(u64::MAX);
        one.saturating_mul(u64::from(self.settings.max_empty_reads))
    }

    /// Takes in received bytes, splitting them into lines. A line longer
    /// than [`MAX_LINE_BYTES`] is reported once and the rest of it, up to
    /// the next newline, is dropped so its tail cannot pass for a reply.
    fn ingest(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.discarding {
                if b == TERMINATOR {
                    self.discarding = false;
                }
                continue;
            }
            if b == TERMINATOR {
                let mut line = std::mem::take(&mut self.partial);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                self.queue(RxItem::Line(line));
            } else if self.partial.len() >= MAX_LINE_BYTES {
                let head = std::mem::take(&mut self.partial);
                self.queue(RxItem::Oversized(head));
                self.discarding = true;
            } else {
                self.partial.push(b);
            }
        }
    }

    fn queue(&mut self, item: RxItem) {
        if self.lines.len() < MAX_QUEUED_LINES {
            self.lines.push_back(item);
        }
    }

    /// Reads until a complete line is queued, bounded by
    /// [`Settings::max_empty_reads`] empty reads.
    fn read_item(&mut self) -> Result<RxItem, InstrumentError> {
        let mut empty = 0u32;
        loop {
            if let Some(item) = self.lines.pop_front() {
                return Ok(item);
            }
            let mut chunk = [0u8; 64];
            match self.link.read(&mut chunk, self.settings.read_timeout) {
                Ok(0) => {
                    empty += 1;
                    if empty >= self.settings.max_empty_reads.max(1) {
                        self.resync = true;
                        return Err(InstrumentError::Timeout {
                            waited_ms: self.waited_ms(),
                        });
                    }
                }
                Ok(n) => {
                    let n = n.min(chunk.len());
                    self.ingest(&chunk[..n]);
                }
                Err(e) => {
                    self.resync = true;
                    return Err(link_error(&e));
                }
            }
        }
    }

    /// Drops everything stale before a new command. After a failure it also
    /// reads off whatever is still arriving (a late reply), briefly.
    fn prepare(&mut self) -> Result<(), InstrumentError> {
        self.lines.clear();
        self.partial.clear();
        if self.resync {
            for _ in 0..MAX_DRAIN_READS {
                let mut chunk = [0u8; 64];
                match self.link.read(&mut chunk, self.settings.drain_timeout) {
                    Ok(0) => break,
                    // Through `ingest`, so the tail of an oversized line
                    // still ends the discard at its newline.
                    Ok(n) => self.ingest(&chunk[..n.min(chunk.len())]),
                    Err(e) => return Err(link_error(&e)),
                }
            }
            self.lines.clear();
            self.partial.clear();
            self.resync = false;
        }
        Ok(())
    }

    fn send(&mut self, command: &'static [u8]) -> Result<(), InstrumentError> {
        self.prepare()?;
        let mut out = Vec::with_capacity(command.len() + 1);
        out.extend_from_slice(command);
        out.push(TERMINATOR);
        self.link.write_all(&out).map_err(|e| {
            self.resync = true;
            link_error(&e)
        })
    }

    /// Sends a query and returns its reply line, skipping up to
    /// [`MAX_STRAY_LINES`] leftover `OK`s and empty lines.
    fn query(&mut self, command: &'static [u8]) -> Result<Vec<u8>, InstrumentError> {
        self.send(command)?;
        let mut strays = 0;
        loop {
            match self.read_item()? {
                RxItem::Oversized(head) => {
                    self.resync = true;
                    return Err(malformed(&head));
                }
                RxItem::Line(line) => {
                    let stray = line.is_empty() || line.as_slice() == b"OK";
                    if !stray {
                        return Ok(line);
                    }
                    strays += 1;
                    if strays > MAX_STRAY_LINES {
                        self.resync = true;
                        return Err(malformed(&line));
                    }
                }
            }
        }
    }

    /// Sends a query and parses the reply, mapping a parse failure to
    /// [`InstrumentError::Malformed`] carrying the reply.
    fn query_parsed<T>(
        &mut self,
        command: &'static [u8],
        parse: impl FnOnce(&[u8]) -> Result<T, ParseError>,
    ) -> Result<(T, Vec<u8>), InstrumentError> {
        let line = self.query(command)?;
        match parse(&line) {
            Ok(v) => Ok((v, line)),
            Err(_) => {
                self.resync = true;
                Err(malformed(&line))
            }
        }
    }

    /// Sends a set command and reads its `OK` or `nOK`.
    fn set(&mut self, command: &'static [u8]) -> Result<(), InstrumentError> {
        self.send(command)?;
        let line = match self.read_item()? {
            RxItem::Line(line) => line,
            RxItem::Oversized(head) => {
                self.resync = true;
                return Err(malformed(&head));
            }
        };
        match parse_ack(&line) {
            Ok(true) => Ok(()),
            Ok(false) => Err(InstrumentError::Rejected(WorldText::from_bytes_lossy(
                &line,
                RAW_TEXT_MAX_BYTES,
            ))),
            Err(_) => {
                self.resync = true;
                Err(malformed(&line))
            }
        }
    }

    fn ready(&self) -> Result<(), InstrumentError> {
        if self.identity_changed {
            return Err(InstrumentError::IdentityChanged);
        }
        if self.first_identity.is_none() {
            return Err(InstrumentError::Unsupported("identify the meter first"));
        }
        Ok(())
    }

    fn identify_inner(&mut self) -> Result<Identity, InstrumentError> {
        if self.identity_changed {
            return Err(InstrumentError::IdentityChanged);
        }
        let (idn, line) = self.query_parsed(CMD_IDN, parse_idn)?;
        if idn.family.is_none() {
            // A meter outside the XDM1041/XDM1241 family: its command set is
            // not this one. The reply is carried, never shown.
            return Err(malformed(&line));
        }
        let identity = Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::Multimeter,
            endpoint: self.endpoint.clone(),
            claimed: Some(WorldText::from_bytes_lossy(&line, RAW_TEXT_MAX_BYTES)),
            model: Some(idn.model),
            serial: Some(idn.serial),
            firmware: Some(idn.firmware),
        };
        match &self.first_identity {
            Some(first) if !first.same_instrument(&identity) => {
                self.identity_changed = true;
                Err(InstrumentError::IdentityChanged)
            }
            Some(_) => Ok(identity),
            None => {
                self.first_identity = Some(identity.clone());
                Ok(identity)
            }
        }
    }

    fn observation(
        &self,
        source: &Ident,
        function: Function,
        value: sawbones_reading::DecimalValue,
        address: &'static [u8],
        raw: &[u8],
        received_at: UtcNanos,
    ) -> Result<Observation, InstrumentError> {
        let quantity = Ident::new(function.quantity())
            .map_err(|_| InstrumentError::Unsupported("quantity name"))?;
        let unit = function.unit().and_then(|u| Unit::new(u).ok());
        let unit_basis = if unit.is_some() {
            UnitBasis::DeclaredBySource
        } else {
            UnitBasis::Unknown
        };
        let address = std::str::from_utf8(address).unwrap_or("");
        Ok(Observation {
            source_id: source.clone(),
            quantity,
            value,
            unit,
            unit_basis,
            received_at,
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: self.settings.timestamp_uncertainty_ns,
            },
            provenance: provenance(Transport::Serial, &self.endpoint, address, raw),
        })
    }

    fn poll_inner(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.ready()?;
        let mut report = PollReport::empty();
        let mut out = Vec::new();

        let (function, raw) = self.query_parsed(CMD_FUNC, parse_function)?;
        let Some(function) = function else {
            // The main display always has a function.
            return Err(malformed(&raw));
        };
        report.function = Some(function);

        let (m1, raw1) = self.query_parsed(CMD_MEAS1, parse_measurement)?;
        let at1 = self.clock.now();

        let (function2, _) = self.query_parsed(CMD_FUNC2, parse_function)?;
        report.secondary_function = function2;
        let secondary = match function2 {
            Some(f2) => {
                let (m2, raw2) = self.query_parsed(CMD_MEAS2, parse_measurement)?;
                Some((f2, m2, raw2, self.clock.now()))
            }
            None => None,
        };

        // Ask the function again: if the dial moved during the poll, the
        // unit of the readings above is not known.
        let (after, _) = self.query_parsed(CMD_FUNC, parse_function)?;
        if after != Some(function) {
            report.primary = ChannelStatus::FunctionChanged;
            report.secondary = ChannelStatus::FunctionChanged;
            self.last_poll = report;
            return Ok(Vec::new());
        }

        report.primary = match m1 {
            Measurement::Value(v) => {
                out.push(self.observation(
                    &self.primary_source,
                    function,
                    v,
                    CMD_MEAS1,
                    &raw1,
                    at1,
                )?);
                ChannelStatus::Value
            }
            Measurement::Overload => {
                ChannelStatus::Overload(WorldText::from_bytes_lossy(&raw1, RAW_TEXT_MAX_BYTES))
            }
            // The main display answering NONe is not something it does.
            Measurement::Off => return Err(malformed(&raw1)),
        };
        report.secondary = match secondary {
            None => ChannelStatus::Off,
            Some((f2, m2, raw2, at2)) => match m2 {
                Measurement::Value(v) => {
                    out.push(self.observation(
                        &self.secondary_source,
                        f2,
                        v,
                        CMD_MEAS2,
                        &raw2,
                        at2,
                    )?);
                    ChannelStatus::Value
                }
                Measurement::Overload => {
                    ChannelStatus::Overload(WorldText::from_bytes_lossy(&raw2, RAW_TEXT_MAX_BYTES))
                }
                // Switched off between FUNC2? and MEAS2?.
                Measurement::Off => ChannelStatus::Off,
            },
        };
        self.last_poll = report;
        Ok(out)
    }

    fn configure_inner(
        &mut self,
        change: &ConfigChange,
        effect: ConfigEffect,
    ) -> Result<ConfigOutcome, InstrumentError> {
        self.ready()?;
        let value = change.value.as_str();
        let confirmed = match change.setting.as_str() {
            "function" => {
                let f = Function::from_quantity(value)
                    .ok_or(InstrumentError::Unsupported("unknown function"))?;
                self.set(f.set_command())?;
                let (back, _) = self.query_parsed(CMD_FUNC, parse_function)?;
                back == Some(f)
            }
            "range" => {
                let (current, raw) = self.query_parsed(CMD_FUNC, parse_function)?;
                let current = current.ok_or_else(|| malformed(&raw))?;
                if value == "auto" {
                    if current.ranges().is_empty() {
                        return Err(InstrumentError::Unsupported(
                            "this function has no selectable range",
                        ));
                    }
                    self.set(CMD_AUTO_ON)?;
                    let (auto, _) = self.query_parsed(CMD_AUTO1, parse_auto)?;
                    auto
                } else {
                    let n = current
                        .range_number(value)
                        .ok_or(InstrumentError::Unsupported(
                            "range not available in the current function",
                        ))?;
                    self.set(range_command(n))?;
                    let (auto, _) = self.query_parsed(CMD_AUTO1, parse_auto)?;
                    let back = self.query(CMD_RANGE1)?;
                    !auto && parse_range(&back, current) == Some(value)
                }
            }
            "rate" => {
                let r =
                    Rate::from_name(value).ok_or(InstrumentError::Unsupported("unknown rate"))?;
                self.set(r.set_command())?;
                let (back, _) = self.query_parsed(CMD_RATE, parse_rate)?;
                back == r
            }
            _ => return Err(InstrumentError::Unsupported("unknown setting")),
        };
        Ok(ConfigOutcome {
            change: change.clone(),
            effect,
            confirmed,
        })
    }
}

/// The `RANGE <n>` command for a 1-based range number. The manual gives the
/// parameter as the range's number; **to verify**.
const fn range_command(n: u8) -> &'static [u8] {
    match n {
        1 => b"RANGE 1",
        2 => b"RANGE 2",
        3 => b"RANGE 3",
        4 => b"RANGE 4",
        5 => b"RANGE 5",
        6 => b"RANGE 6",
        _ => b"RANGE 7",
    }
}

impl<L: Link> Instrument for Xdm1241<L> {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::Multimeter
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        let outcome = self.identify_inner();
        let now = self.clock.now();
        self.health.record(now, outcome)
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        self.last_poll = PollReport::empty();
        let outcome = self.poll_inner();
        let now = self.clock.now();
        self.health.record(now, outcome)
    }

    fn health(&self) -> Health {
        self.health.health()
    }
}

impl<L: Link> Configurable for Xdm1241<L> {
    /// `function`: the effect of the function chosen (see
    /// [`Function::effect`]). `range` (`auto` or a name from
    /// [`Function::ranges`]) and `rate` (`slow`, `medium`, `fast`):
    /// [`ConfigEffect::InstrumentOnly`].
    fn effect_of(&self, change: &ConfigChange) -> Result<ConfigEffect, InstrumentError> {
        let value = change.value.as_str();
        match change.setting.as_str() {
            "function" => Function::from_quantity(value)
                .map(Function::effect)
                .ok_or(InstrumentError::Unsupported("unknown function")),
            "range" if value == "auto" || is_known_range(value) => Ok(ConfigEffect::InstrumentOnly),
            "range" => Err(InstrumentError::Unsupported("unknown range")),
            "rate" if Rate::from_name(value).is_some() => Ok(ConfigEffect::InstrumentOnly),
            "rate" => Err(InstrumentError::Unsupported("unknown rate")),
            _ => Err(InstrumentError::Unsupported("unknown setting")),
        }
    }

    /// Sends the set command, maps `nOK` to [`InstrumentError::Rejected`],
    /// then reads the setting back. `confirmed` comes from the read-back
    /// only: old firmware answers `OK` to anything. A read-back that times
    /// out or cannot be parsed is an error (the change may or may not have
    /// happened; the host should poll before trusting the meter's state).
    fn configure(&mut self, change: &ConfigChange) -> Result<ConfigOutcome, InstrumentError> {
        // An unknown setting or value is refused before anything is sent and
        // does not count against the meter's health.
        let effect = self.effect_of(change)?;
        let outcome = self.configure_inner(change, effect);
        let now = self.clock.now();
        self.health.record(now, outcome)
    }
}
