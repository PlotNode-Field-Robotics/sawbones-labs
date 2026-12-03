//! The host: owns the instruments, polls them on the injected clock,
//! re-identifies them after any trouble, cross-checks the operator's pairs
//! and is the one place a [`Reading`] is made.
//!
//! The loop is pure: [`Host::tick`] reads the clock once, services every
//! instrument that is due and returns. Nothing here sleeps or reads the
//! system clock, so a test drives it with a `ManualClock`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use sawbones_instrument::{
    corroborate, tier_for, Agreement, Clock, ConfigChange, ConfigEffect, ConfigOutcome,
    Configurable, Health, HealthCounters, HealthState, Identity, Instrument, InstrumentError,
    NotComparable, Tolerance,
};
use sawbones_powerz::{EnergyIntegrator, EnergyTotals, IntegratorError, Sample};
use sawbones_reading::{Ident, Observation, Reading, Trust, UtcNanos};

use crate::config::{Config, InstrumentConfig, Kind, PairConfig};
use crate::readers::{CHANNEL_IBUS, CHANNEL_VBUS, UNIT_AMP, UNIT_VOLT};

/// The most entries the configuration-change log keeps.
pub const CONFIG_LOG_MAX: usize = 256;

/// A reader the host owns. The meter is the one reader whose own settings
/// can be changed.
pub enum Driver {
    /// A read-only reader.
    Plain(Box<dyn Instrument>),
    /// A reader whose own settings can be changed ([`Configurable`]).
    Configurable(Box<dyn Configurable>),
}

impl std::fmt::Debug for Driver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (what, id) = match self {
            Driver::Plain(i) => ("Plain", i.id().clone()),
            Driver::Configurable(i) => ("Configurable", i.id().clone()),
        };
        f.debug_tuple(what).field(&id).finish()
    }
}

impl Driver {
    fn instrument(&mut self) -> &mut dyn Instrument {
        match self {
            Driver::Plain(i) => i.as_mut(),
            Driver::Configurable(i) => i.as_mut(),
        }
    }

    fn health(&self) -> Health {
        match self {
            Driver::Plain(i) => i.health(),
            Driver::Configurable(i) => i.health(),
        }
    }
}

/// Opens (or re-opens) an instrument's reader. Called at start, and again
/// after the host dropped a reader that faulted or lost its link, so a
/// replugged port or a renumbered sysfs directory is found afresh.
pub type Opener = Box<dyn FnMut() -> Result<Driver, InstrumentError>>;

/// Where every reading goes once the host has stamped it. The export outbox
/// is built elsewhere; it implements this.
pub trait ReadingSink {
    /// Takes one reading, in the order the host made them.
    fn on_reading(&mut self, reading: &Reading);
}

/// A sink that keeps nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSink;

impl ReadingSink for NoSink {
    fn on_reading(&mut self, _reading: &Reading) {}
}

/// Why an instrument's readings are withheld.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Withheld {
    /// Its reader could not be opened (no port, no sysfs directory).
    OpenFailed,
    /// It did not identify.
    IdentifyFailed,
    /// It identified as a different instrument (model, serial or firmware)
    /// from the one the host pinned at start.
    IdentityChanged,
    /// Its reader faulted (repeated failures in a row).
    Faulted,
    /// Its link went away; it must identify again before it is trusted.
    LinkLost,
}

impl Withheld {
    /// A host-written sentence for the tools.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Withheld::OpenFailed => "its reader could not be opened (no port or no sysfs directory)",
            Withheld::IdentifyFailed => "it did not identify",
            Withheld::IdentityChanged => {
                "it identified as a different instrument from the one pinned at start (model, serial or firmware differ); readings stay withheld until it identifies as the pinned instrument again, or the operator checks it and restarts saw-bench"
            }
            Withheld::Faulted => "its reader faulted after repeated failures in a row",
            Withheld::LinkLost => "its link went away",
        }
    }
}

/// Where an instrument is in the host's life cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotState {
    /// Not identified yet. Nothing is served.
    Starting,
    /// Identified as the pinned instrument. Readings are served.
    Serving,
    /// Readings are withheld until the host re-identifies it.
    Withheld(Withheld),
}

impl SlotState {
    /// A host-written word or phrase for the tools.
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            SlotState::Starting => "starting, not identified yet".to_owned(),
            SlotState::Serving => "serving".to_owned(),
            SlotState::Withheld(w) => format!("withheld: {}", w.reason()),
        }
    }
}

/// The kind of an instrument error, with no outside text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// Not there.
    Absent,
    /// No answer in time.
    Timeout,
    /// Refused.
    Rejected,
    /// An answer that could not be parsed.
    Malformed,
    /// A different instrument.
    IdentityChanged,
    /// A link or operating-system error.
    Io,
    /// A request the reader does not support.
    Unsupported,
}

impl ErrorKind {
    fn of(e: &InstrumentError) -> Self {
        match e {
            InstrumentError::Absent(_) => ErrorKind::Absent,
            InstrumentError::Timeout { .. } => ErrorKind::Timeout,
            InstrumentError::Rejected(_) => ErrorKind::Rejected,
            InstrumentError::Malformed(_) => ErrorKind::Malformed,
            InstrumentError::IdentityChanged => ErrorKind::IdentityChanged,
            InstrumentError::Unsupported(_) => ErrorKind::Unsupported,
            // `InstrumentError` is non-exhaustive: anything new is a link
            // problem until the host learns otherwise.
            _ => ErrorKind::Io,
        }
    }

    /// A host-written phrase.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            ErrorKind::Absent => "not present",
            ErrorKind::Timeout => "no answer in time",
            ErrorKind::Rejected => "refused the request",
            ErrorKind::Malformed => "an answer that could not be parsed",
            ErrorKind::IdentityChanged => "identity changed",
            ErrorKind::Io => "a link error",
            ErrorKind::Unsupported => "a request the reader does not support",
        }
    }
}

/// One channel's readings: the latest observation (for cross-checks) and
/// the readings the host made from it, oldest first.
#[derive(Debug, Clone)]
pub struct Channel {
    latest: Observation,
    history: VecDeque<Reading>,
}

impl Channel {
    /// The latest observation.
    #[must_use]
    pub const fn latest_observation(&self) -> &Observation {
        &self.latest
    }

    /// The readings kept, oldest first.
    #[must_use]
    pub const fn history(&self) -> &VecDeque<Reading> {
        &self.history
    }

    /// The newest reading.
    #[must_use]
    pub fn latest(&self) -> Option<&Reading> {
        self.history.back()
    }
}

/// One instrument and everything the host knows about it.
pub struct Slot {
    config: InstrumentConfig,
    opener: Opener,
    driver: Option<Driver>,
    pinned: Option<Identity>,
    latest_identity: Option<Identity>,
    state: SlotState,
    next_due: UtcNanos,
    health: Health,
    last_error: Option<ErrorKind>,
    opens: u64,
    reidentified: u64,
    foreign: u64,
    channels: BTreeMap<String, Channel>,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slot")
            .field("id", &self.config.id)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Slot {
    /// The operator's configuration for it.
    #[must_use]
    pub const fn config(&self) -> &InstrumentConfig {
        &self.config
    }

    /// Its id.
    #[must_use]
    pub const fn id(&self) -> &Ident {
        &self.config.id
    }

    /// Its state.
    #[must_use]
    pub const fn state(&self) -> SlotState {
        self.state
    }

    /// The identity pinned at its first successful identify.
    #[must_use]
    pub const fn pinned(&self) -> Option<&Identity> {
        self.pinned.as_ref()
    }

    /// The identity it gave most recently (differs from the pinned one when
    /// the state is [`Withheld::IdentityChanged`]).
    #[must_use]
    pub const fn latest_identity(&self) -> Option<&Identity> {
        self.latest_identity.as_ref()
    }

    /// Its reader's health after the last call (kept when a reader is
    /// dropped).
    #[must_use]
    pub const fn health(&self) -> Health {
        self.health
    }

    /// The kind of the last error, if the last call failed.
    #[must_use]
    pub const fn last_error(&self) -> Option<ErrorKind> {
        self.last_error
    }

    /// How many times its reader was opened.
    #[must_use]
    pub const fn opens(&self) -> u64 {
        self.opens
    }

    /// How many times it was re-identified as the pinned instrument after
    /// being withheld.
    #[must_use]
    pub const fn reidentified(&self) -> u64 {
        self.reidentified
    }

    /// Observations dropped because their `source_id` did not start with
    /// this instrument's id (a reader bug; never served).
    #[must_use]
    pub const fn foreign(&self) -> u64 {
        self.foreign
    }

    /// Its channels, by `source_id`. Empty while it is not serving.
    #[must_use]
    pub fn channels(&self) -> &BTreeMap<String, Channel> {
        &self.channels
    }

    /// Whether readings from it are served now.
    #[must_use]
    pub fn is_serving(&self) -> bool {
        self.state == SlotState::Serving
    }

    fn withhold(&mut self, why: Withheld) {
        self.state = SlotState::Withheld(why);
        // Nothing withheld is served or compared, so stale values cannot
        // leak out after the instrument stops being trusted.
        self.channels.clear();
    }

    fn drop_driver(&mut self) {
        self.driver = None;
    }

    fn record_call(&mut self, outcome: Result<(), &InstrumentError>) {
        if let Some(d) = &self.driver {
            self.health = d.health();
        }
        self.last_error = outcome.err().map(ErrorKind::of);
    }
}

/// Which side of a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PairSide {
    /// Side `a`.
    A,
    /// Side `b`.
    B,
}

/// The verdict on a pair at one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PairVerdict {
    /// Within tolerance: both new readings earn the measured tier.
    Agree,
    /// Comparable, and further apart than the tolerance. Neither is measured.
    Disagree,
    /// Not comparable (units, time apart, same instrument).
    NotComparable(NotComparable),
    /// The two sides report different quantities (the meter is on another
    /// function than the node the pair is for).
    QuantityMismatch,
    /// A side has no current reading (never polled, or withheld).
    Waiting(PairSide),
}

/// One check of a pair.
#[derive(Debug, Clone)]
pub struct PairCheck {
    /// The verdict.
    pub verdict: PairVerdict,
    /// When the host made the check.
    pub at: UtcNanos,
    /// Side `a`'s observation, if it had one.
    pub a: Option<Observation>,
    /// Side `b`'s observation, if it had one.
    pub b: Option<Observation>,
}

/// A pair and its record.
#[derive(Debug, Clone)]
pub struct PairStatus {
    config: PairConfig,
    tolerance: Tolerance,
    last: Option<PairCheck>,
    agree: u64,
    disagree: u64,
    not_comparable: u64,
    last_disagreement: Option<UtcNanos>,
}

impl PairStatus {
    /// The operator's configuration.
    #[must_use]
    pub const fn config(&self) -> &PairConfig {
        &self.config
    }

    /// The last check, if any.
    #[must_use]
    pub const fn last(&self) -> Option<&PairCheck> {
        self.last.as_ref()
    }

    /// Checks that agreed, disagreed, or could not compare (wrong
    /// quantity included).
    #[must_use]
    pub const fn counts(&self) -> (u64, u64, u64) {
        (self.agree, self.disagree, self.not_comparable)
    }

    /// When the pair last disagreed.
    #[must_use]
    pub const fn last_disagreement(&self) -> Option<UtcNanos> {
        self.last_disagreement
    }
}

/// Host-computed energy for one power meter, from its VBUS and IBUS
/// readings. A derived number, never a device reading.
#[derive(Debug, Clone)]
pub struct Energy {
    integrator: EnergyIntegrator,
    refused: u64,
    since: Option<UtcNanos>,
}

impl Energy {
    fn new(poll_ms: u64) -> Self {
        // A gap longer than three poll periods is not integrated: the meter
        // was away, and a straight line across the gap would be a guess.
        let max_gap = poll_ms.saturating_mul(3).saturating_mul(1_000_000);
        Energy {
            integrator: EnergyIntegrator::with_max_gap_ns(max_gap),
            refused: 0,
            since: None,
        }
    }

    /// The totals so far.
    #[must_use]
    pub fn totals(&self) -> EnergyTotals {
        self.integrator.totals()
    }

    /// Sample pairs the integrator refused (time going back, negative volts)
    /// or that could not be read as whole milli-units.
    #[must_use]
    pub const fn refused(&self) -> u64 {
        self.refused
    }

    /// When the first sample was taken.
    #[must_use]
    pub const fn since(&self) -> Option<UtcNanos> {
        self.since
    }
}

/// A reading over the bench's voltage limit.
#[derive(Debug, Clone)]
pub struct LimitException {
    /// The reading.
    pub reading: Reading,
}

/// Why a change to an instrument's own settings was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigureRefusal {
    /// No instrument has that id.
    UnknownInstrument,
    /// The instrument is not serving now.
    NotServing(SlotState),
    /// The instrument's settings cannot be changed by the host.
    NotConfigurable,
    /// The reader does not know the setting or value.
    Unsupported(&'static str),
    /// The change applies a stimulus and the operator has not allowed that
    /// (decision #311).
    StimulusNotAllowed,
    /// The instrument was asked and the change failed.
    Failed(ErrorKind),
}

impl std::fmt::Display for ConfigureRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigureRefusal::UnknownInstrument => {
                f.write_str("no instrument has that id; call inventory")
            }
            ConfigureRefusal::NotServing(state) => {
                write!(f, "the instrument is not serving: {}", state.describe())
            }
            ConfigureRefusal::NotConfigurable => {
                f.write_str("this instrument's settings cannot be changed by the host")
            }
            ConfigureRefusal::Unsupported(why) => write!(f, "not supported: {why}"),
            ConfigureRefusal::StimulusNotAllowed => f.write_str(
                "refused: this change makes the meter drive a test current or voltage into whatever its probes touch, or drops its input resistance (a current function). By decision #311 that is refused unless the operator's configuration file sets allow_stimulus = true",
            ),
            ConfigureRefusal::Failed(kind) => {
                write!(f, "the meter was asked and the change failed: {}", kind.describe())
            }
        }
    }
}

/// What happened to one requested change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigResult {
    /// Made; `confirmed` says whether the read-back matched.
    Applied {
        /// The read-back matched.
        confirmed: bool,
    },
    /// Not made.
    Refused(ConfigureRefusal),
}

/// One entry of the configuration-change log. Every request is logged, the
/// refused ones too, with the effect the reader classed it as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLogEntry {
    /// When it was asked.
    pub at: UtcNanos,
    /// The instrument asked about.
    pub instrument: Ident,
    /// The change.
    pub change: ConfigChange,
    /// The effect, if the reader could class it.
    pub effect: Option<ConfigEffect>,
    /// What happened.
    pub result: ConfigResult,
}

/// Counts of what one [`Host::tick`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Instruments serviced (due this tick).
    pub serviced: usize,
    /// Readings made.
    pub readings: usize,
    /// Of those, readings that earned the measured tier.
    pub measured: usize,
}

/// The bench host.
pub struct Host {
    config: Config,
    clock: Arc<dyn Clock>,
    slots: Vec<Slot>,
    pairs: Vec<PairStatus>,
    energy: BTreeMap<usize, Energy>,
    sink: Box<dyn ReadingSink>,
    exceptions: u64,
    last_exception: Option<LimitException>,
    config_log: VecDeque<ConfigLogEntry>,
    readings: u64,
    measured: u64,
    ticks: u64,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("slots", &self.slots)
            .field("ticks", &self.ticks)
            .finish_non_exhaustive()
    }
}

/// Whole milli-units from exact decimal text with at most three decimals
/// (`5.012` is 5012, `-0.25` is -250). `None` for anything else.
#[must_use]
pub fn parse_milli(text: &str) -> Option<i64> {
    let (negative, digits) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let (whole, frac) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty()
        || whole.len() > 15
        || frac.len() > 3
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut value: i64 = whole.parse().ok()?;
    value = value.checked_mul(1000)?;
    let mut scale = 100;
    for b in frac.bytes() {
        value = value.checked_add(i64::from(b - b'0') * scale)?;
        scale /= 10;
    }
    Some(if negative { -value } else { value })
}

impl Host {
    /// A host for `config`, on `clock`, with `open` making each
    /// instrument's [`Opener`]. Nothing is opened until the first tick.
    pub fn new(
        config: Config,
        clock: Arc<dyn Clock>,
        mut open: impl FnMut(&InstrumentConfig) -> Opener,
    ) -> Self {
        let now = clock.now();
        let slots: Vec<Slot> = config
            .instruments
            .iter()
            .map(|c| Slot {
                config: c.clone(),
                opener: open(c),
                driver: None,
                pinned: None,
                latest_identity: None,
                state: SlotState::Starting,
                next_due: now,
                health: HealthCounters::new().health(),
                last_error: None,
                opens: 0,
                reidentified: 0,
                foreign: 0,
                channels: BTreeMap::new(),
            })
            .collect();
        let energy = slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.config.kind == Kind::Km003c)
            .map(|(i, s)| (i, Energy::new(s.config.poll_ms)))
            .collect();
        let pairs = config
            .pairs
            .iter()
            .map(|p| PairStatus {
                tolerance: Tolerance {
                    relative_ppm: p.relative_ppm,
                    // For the comparison only: never serialised or hashed.
                    absolute: p.absolute.as_f64(),
                },
                config: p.clone(),
                last: None,
                agree: 0,
                disagree: 0,
                not_comparable: 0,
                last_disagreement: None,
            })
            .collect();
        Host {
            config,
            clock,
            slots,
            pairs,
            energy,
            sink: Box::new(NoSink),
            exceptions: 0,
            last_exception: None,
            config_log: VecDeque::new(),
            readings: 0,
            measured: 0,
            ticks: 0,
        }
    }

    /// Hands every reading the host makes to `sink` from now on.
    pub fn set_sink(&mut self, sink: Box<dyn ReadingSink>) {
        self.sink = sink;
    }

    /// The configuration.
    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// The clock's time now.
    #[must_use]
    pub fn now(&self) -> UtcNanos {
        self.clock.now()
    }

    /// The clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The instruments, in configuration order.
    #[must_use]
    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    /// The instrument with this id.
    #[must_use]
    pub fn slot(&self, id: &str) -> Option<&Slot> {
        self.slots.iter().find(|s| s.config.id.as_str() == id)
    }

    /// The pairs, in configuration order.
    #[must_use]
    pub fn pairs(&self) -> &[PairStatus] {
        &self.pairs
    }

    /// Host-computed energy, per power meter id.
    pub fn energy(&self) -> impl Iterator<Item = (&Ident, &Energy)> {
        self.energy
            .iter()
            .map(|(i, e)| (&self.slots[*i].config.id, e))
    }

    /// Readings over the bench's voltage limit so far, and the latest one.
    #[must_use]
    pub const fn limit_exceptions(&self) -> (u64, Option<&LimitException>) {
        (self.exceptions, self.last_exception.as_ref())
    }

    /// The configuration-change log, oldest first.
    #[must_use]
    pub const fn config_log(&self) -> &VecDeque<ConfigLogEntry> {
        &self.config_log
    }

    /// Readings made so far, and how many of them earned the measured tier.
    #[must_use]
    pub const fn readings_made(&self) -> (u64, u64) {
        (self.readings, self.measured)
    }

    /// Ticks run so far.
    #[must_use]
    pub const fn ticks(&self) -> u64 {
        self.ticks
    }

    /// When the next instrument is due, if there is any instrument.
    #[must_use]
    pub fn next_due(&self) -> Option<UtcNanos> {
        self.slots.iter().map(|s| s.next_due).min()
    }

    /// One pass of the loop: services every instrument that is due, checks
    /// the pairs touched by new observations, stamps the tiers and hands the
    /// readings on.
    pub fn tick(&mut self) -> TickReport {
        let now = self.clock.now();
        self.ticks = self.ticks.saturating_add(1);
        let mut report = TickReport::default();
        let mut fresh: Vec<(usize, Observation)> = Vec::new();
        for i in 0..self.slots.len() {
            if self.slots[i].next_due.as_unix_nanos() > now.as_unix_nanos() {
                continue;
            }
            report.serviced += 1;
            let period = i64::try_from(self.slots[i].config.poll_ms.saturating_mul(1_000_000))
                .unwrap_or(i64::MAX);
            self.slots[i].next_due = now.saturating_add_nanos(period);
            let start = fresh.len();
            self.service(i, &mut fresh);
            self.feed_energy(i, &fresh[start..]);
        }
        if fresh.is_empty() {
            return report;
        }
        // The newest observation per source becomes its channel's latest,
        // before the pairs are checked.
        for (i, o) in &fresh {
            let slot = &mut self.slots[*i];
            let key = o.source_id.as_str().to_owned();
            match slot.channels.get_mut(&key) {
                Some(c) => c.latest = o.clone(),
                None => {
                    slot.channels.insert(
                        key,
                        Channel {
                            latest: o.clone(),
                            history: VecDeque::new(),
                        },
                    );
                }
            }
        }
        let agreed = self.check_pairs(&fresh, now);
        for (i, o) in fresh {
            // Only an agreeing configured pair earns measured, and only for
            // the observation the pair actually compared.
            let earned = agreed.iter().any(|(slot, a)| *slot == i && *a == o);
            let tier = if earned {
                Trust::Measured
            } else {
                Trust::Unverified
            };
            let reading = Reading::from_observation_host_only(o, tier);
            self.check_limit(&reading);
            self.sink.on_reading(&reading);
            self.readings = self.readings.saturating_add(1);
            report.readings += 1;
            if tier == Trust::Measured {
                self.measured = self.measured.saturating_add(1);
                report.measured += 1;
            }
            let history = self.config.history;
            if let Some(c) = self.slots[i].channels.get_mut(reading.source_id().as_str()) {
                c.history.push_back(reading);
                while c.history.len() > history {
                    c.history.pop_front();
                }
            }
        }
        report
    }

    /// Opens, identifies and polls one instrument.
    fn service(&mut self, i: usize, fresh: &mut Vec<(usize, Observation)>) {
        let slot = &mut self.slots[i];
        if slot.driver.is_none() {
            match (slot.opener)() {
                Ok(d) => {
                    slot.driver = Some(d);
                    slot.opens = slot.opens.saturating_add(1);
                }
                Err(e) => {
                    slot.last_error = Some(ErrorKind::of(&e));
                    if slot.state != SlotState::Withheld(Withheld::IdentityChanged) {
                        slot.withhold(Withheld::OpenFailed);
                    }
                    return;
                }
            }
        }
        if slot.state != SlotState::Serving && !Self::identify(slot) {
            return;
        }
        let Some(driver) = slot.driver.as_mut() else {
            return;
        };
        let polled = driver.instrument().poll();
        slot.record_call(polled.as_ref().map(|_| ()));
        match polled {
            Ok(observations) => {
                if slot.health.state == HealthState::Faulted {
                    Self::fault(slot);
                    return;
                }
                let prefix = format!("{}/", slot.config.id);
                for o in observations {
                    if o.source_id.as_str().starts_with(&prefix) {
                        fresh.push((i, o));
                    } else {
                        slot.foreign = slot.foreign.saturating_add(1);
                    }
                }
            }
            Err(e) => {
                if slot.health.state == HealthState::Faulted {
                    Self::fault(slot);
                } else if matches!(e, InstrumentError::Absent(_)) {
                    slot.withhold(Withheld::LinkLost);
                    slot.drop_driver();
                } else if matches!(e, InstrumentError::IdentityChanged) {
                    slot.withhold(Withheld::IdentityChanged);
                    slot.drop_driver();
                } else if matches!(e, InstrumentError::Io(_)) {
                    // A link error may be an unplug and replug: whatever
                    // answers next must identify as the pinned instrument
                    // before it is served again. The reader is kept; it is
                    // replaced only once it faults.
                    slot.withhold(Withheld::LinkLost);
                }
            }
        }
    }

    fn fault(slot: &mut Slot) {
        let why = if slot.health.identity_changed {
            Withheld::IdentityChanged
        } else {
            Withheld::Faulted
        };
        slot.withhold(why);
        // A fresh reader is opened and identified next time.
        slot.drop_driver();
    }

    /// Identifies a slot's reader and checks it against the pinned identity.
    /// True when the slot is now serving.
    fn identify(slot: &mut Slot) -> bool {
        let Some(driver) = slot.driver.as_mut() else {
            return false;
        };
        let was = slot.state;
        let outcome = driver.instrument().identify();
        slot.record_call(outcome.as_ref().map(|_| ()));
        match outcome {
            Ok(identity) => {
                let same = slot
                    .pinned
                    .as_ref()
                    .is_none_or(|p| p.same_instrument(&identity));
                slot.latest_identity = Some(identity.clone());
                if !same {
                    slot.withhold(Withheld::IdentityChanged);
                    slot.drop_driver();
                    return false;
                }
                if slot.pinned.is_none() {
                    slot.pinned = Some(identity);
                } else if matches!(was, SlotState::Withheld(_)) {
                    slot.reidentified = slot.reidentified.saturating_add(1);
                }
                slot.state = SlotState::Serving;
                true
            }
            Err(e) => {
                let why = match e {
                    InstrumentError::IdentityChanged => Withheld::IdentityChanged,
                    _ if was == SlotState::Withheld(Withheld::IdentityChanged) => {
                        Withheld::IdentityChanged
                    }
                    _ => Withheld::IdentifyFailed,
                };
                slot.withhold(why);
                if matches!(
                    e,
                    InstrumentError::Absent(_) | InstrumentError::IdentityChanged
                ) || slot.health.state == HealthState::Faulted
                {
                    slot.drop_driver();
                }
                false
            }
        }
    }

    /// The current observation of `source`, if its instrument is serving.
    fn current(&self, source: &Ident) -> Option<&Observation> {
        self.slots
            .iter()
            .filter(|s| s.is_serving())
            .find_map(|s| s.channels.get(source.as_str()))
            .map(|c| &c.latest)
    }

    /// Checks every pair one of whose sides has a new observation. Returns
    /// the observations an agreeing pair compared.
    fn check_pairs(
        &mut self,
        fresh: &[(usize, Observation)],
        now: UtcNanos,
    ) -> Vec<(usize, Observation)> {
        let mut agreed = Vec::new();
        for p in 0..self.pairs.len() {
            let (a_side, b_side) = {
                let c = &self.pairs[p].config;
                (c.a.clone(), c.b.clone())
            };
            let touched = fresh
                .iter()
                .any(|(_, o)| o.source_id == a_side.source || o.source_id == b_side.source);
            if !touched {
                continue;
            }
            let a = self.current(&a_side.source).cloned();
            let b = self.current(&b_side.source).cloned();
            let pair = &self.pairs[p];
            let verdict = match (&a, &b) {
                (None, _) => PairVerdict::Waiting(PairSide::A),
                (_, None) => PairVerdict::Waiting(PairSide::B),
                (Some(a), Some(b)) if a.quantity != b.quantity => PairVerdict::QuantityMismatch,
                (Some(a), Some(b)) => {
                    let skew = pair.config.max_skew_ms.saturating_mul(1_000_000);
                    // The one call site of the cross-check. The lead's branch
                    // adds `corroborate_fresh(a, b, tolerance, skew, now,
                    // max_age_ns)`, which also refuses stale readings; it
                    // replaces this call.
                    match corroborate(a, b, pair.tolerance, skew).agreement {
                        Agreement::Agree => PairVerdict::Agree,
                        Agreement::Disagree => PairVerdict::Disagree,
                        Agreement::NotComparable(why) => PairVerdict::NotComparable(why),
                    }
                }
            };
            let pair = &mut self.pairs[p];
            match verdict {
                PairVerdict::Agree => {
                    pair.agree = pair.agree.saturating_add(1);
                    debug_assert_eq!(tier_for(Agreement::Agree), Trust::Measured);
                    for o in [&a, &b].into_iter().flatten() {
                        if let Some((slot, _)) = fresh.iter().find(|(_, f)| f == o) {
                            agreed.push((*slot, o.clone()));
                        }
                    }
                }
                PairVerdict::Disagree => {
                    pair.disagree = pair.disagree.saturating_add(1);
                    pair.last_disagreement = Some(now);
                }
                PairVerdict::NotComparable(_) | PairVerdict::QuantityMismatch => {
                    pair.not_comparable = pair.not_comparable.saturating_add(1);
                }
                PairVerdict::Waiting(_) => {}
            }
            pair.last = Some(PairCheck {
                verdict,
                at: now,
                a,
                b,
            });
        }
        agreed
    }

    /// Feeds a power meter's new VBUS and IBUS into its integrator.
    fn feed_energy(&mut self, i: usize, fresh: &[(usize, Observation)]) {
        let Some(energy) = self.energy.get_mut(&i) else {
            return;
        };
        let id = self.slots[i].config.id.as_str();
        let find = |channel: &str| {
            let source = format!("{id}/{channel}");
            fresh
                .iter()
                .rev()
                .find(|(_, o)| o.source_id.as_str() == source)
                .map(|(_, o)| o)
        };
        let (Some(v), Some(c)) = (find(CHANNEL_VBUS), find(CHANNEL_IBUS)) else {
            return;
        };
        let sample = match (parse_milli(v.value.text()), parse_milli(c.value.text())) {
            (Some(millivolts), Some(milliamps))
                if v.unit.as_ref().is_some_and(|u| u.as_str() == UNIT_VOLT)
                    && c.unit.as_ref().is_some_and(|u| u.as_str() == UNIT_AMP) =>
            {
                Sample {
                    time_ns: v.received_at.as_unix_nanos(),
                    millivolts,
                    milliamps,
                }
            }
            _ => {
                energy.refused = energy.refused.saturating_add(1);
                return;
            }
        };
        match energy.integrator.push(sample) {
            Ok(()) => {
                energy.since.get_or_insert(v.received_at);
            }
            Err(
                IntegratorError::TimeWentBackwards { .. } | IntegratorError::NegativeVoltage { .. },
            ) => {
                energy.refused = energy.refused.saturating_add(1);
            }
        }
    }

    fn check_limit(&mut self, reading: &Reading) {
        let volts = reading.unit().is_some_and(|u| u.as_str() == UNIT_VOLT);
        // For the comparison only: the reading keeps its exact text.
        if volts && reading.value().as_f64().abs() > self.config.bench_max_volts.as_f64() {
            self.exceptions = self.exceptions.saturating_add(1);
            self.last_exception = Some(LimitException {
                reading: reading.clone(),
            });
        }
    }

    /// Asks a configurable instrument (the meter) to change one of its own
    /// settings. Classed first by the reader's [`ConfigEffect`]: a change that
    /// applies a stimulus is refused unless the operator's file sets
    /// `allow_stimulus = true` (decision #311). Every request is logged with
    /// its effect, refused or not.
    ///
    /// Not served as an MCP tool: the bench MVP's tool list is read class
    /// only (see the crate docs and #272).
    ///
    /// # Errors
    ///
    /// [`ConfigureRefusal`] when the change was not made.
    pub fn configure(
        &mut self,
        instrument: &str,
        change: &ConfigChange,
    ) -> Result<ConfigOutcome, ConfigureRefusal> {
        let at = self.clock.now();
        let allow = self.config.allow_stimulus;
        let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.config.id.as_str() == instrument)
        else {
            return Err(ConfigureRefusal::UnknownInstrument);
        };
        let id = slot.config.id.clone();
        let (effect, result) = Self::configure_slot(slot, change, allow);
        let logged = match &result {
            Ok(o) => ConfigResult::Applied {
                confirmed: o.confirmed,
            },
            Err(r) => ConfigResult::Refused(r.clone()),
        };
        self.config_log.push_back(ConfigLogEntry {
            at,
            instrument: id,
            change: change.clone(),
            effect,
            result: logged,
        });
        while self.config_log.len() > CONFIG_LOG_MAX {
            self.config_log.pop_front();
        }
        result
    }

    fn configure_slot(
        slot: &mut Slot,
        change: &ConfigChange,
        allow_stimulus: bool,
    ) -> (
        Option<ConfigEffect>,
        Result<ConfigOutcome, ConfigureRefusal>,
    ) {
        if !slot.is_serving() {
            return (None, Err(ConfigureRefusal::NotServing(slot.state)));
        }
        let Some(Driver::Configurable(meter)) = slot.driver.as_mut() else {
            return (None, Err(ConfigureRefusal::NotConfigurable));
        };
        let effect = match meter.effect_of(change) {
            Ok(effect) => effect,
            Err(InstrumentError::Unsupported(why)) => {
                return (None, Err(ConfigureRefusal::Unsupported(why)))
            }
            Err(e) => return (None, Err(ConfigureRefusal::Failed(ErrorKind::of(&e)))),
        };
        if effect == ConfigEffect::AppliesStimulus && !allow_stimulus {
            return (Some(effect), Err(ConfigureRefusal::StimulusNotAllowed));
        }
        let outcome = meter.configure(change);
        slot.record_call(outcome.as_ref().map(|_| ()));
        if slot.health.state == HealthState::Faulted {
            Self::fault(slot);
        }
        (
            Some(effect),
            outcome.map_err(|e| match e {
                InstrumentError::Unsupported(why) => ConfigureRefusal::Unsupported(why),
                e => ConfigureRefusal::Failed(ErrorKind::of(&e)),
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_milli_takes_exact_decimals_only() {
        let good = [
            ("5.012", 5012),
            ("5", 5000),
            ("0.25", 250),
            ("-0.250", -250),
            ("+1.5", 1500),
            ("0.001", 1),
            ("-0", 0),
            ("123456789012345", 123_456_789_012_345_000),
            ("5.", 5000),
        ];
        for (text, want) in good {
            assert_eq!(parse_milli(text), Some(want), "{text}");
        }
        for bad in [
            "",
            "-",
            ".5",
            "5.0123",
            "1e3",
            "5,0",
            " 5",
            "5 ",
            "--1",
            "0x10",
            "1234567890123456",
            "٣",
            "+",
            "-.5",
        ] {
            assert_eq!(parse_milli(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn withheld_reasons_say_what_to_do_about_an_identity_change() {
        let text = SlotState::Withheld(Withheld::IdentityChanged).describe();
        assert!(text.starts_with("withheld: "));
        assert!(text.contains("pinned"));
        assert_eq!(SlotState::Serving.describe(), "serving");
    }

    #[test]
    fn the_stimulus_refusal_names_decision_311() {
        let text = ConfigureRefusal::StimulusNotAllowed.to_string();
        assert!(text.contains("#311"));
        assert!(text.contains("allow_stimulus = true"));
    }
}
