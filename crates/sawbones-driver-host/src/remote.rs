//! [`RemoteInstrument`]: a driver process behind `Instrument` and
//! `Configurable`, so the existing synchronous host loop uses it unchanged.
//!
//! The life of one process: spawn from the sealed copy through the launcher,
//! `hello`, the stage-2 check, `describe` (byte for byte), `probe`, `open`.
//! Any fault (a missed deadline, a malformed frame, a frame over the limit, a
//! reply to an unknown id, an exit, three refused writes) counts against
//! health, kills the process, and schedules a restart after the back-off
//! (1 s doubling to 30 s by default, as the host's reopen back-off does).
//! Counters carry over to the new process. A restarted driver must give the
//! identity pinned at first open, or the instrument is withheld.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sawbones_driver_protocol::{
    LinkSpec, ProbeResult, Reply, Request, Version, WireError, PROTOCOL_MAJOR,
};
use sawbones_instrument::{
    Clock, ConfigChange, ConfigEffect, ConfigOutcome, Configurable, Health, HealthCounters,
    Identity, Instrument, InstrumentError, InstrumentKind, SystemClock,
};
use sawbones_reading::{Ident, Observation, WorldText};

use crate::admit::AdmittedDriver;
use crate::broker::{LinkSet, WriteCheck};
use crate::config::{Limits, SpawnSpec};
use crate::process::{CallError, DriverProcess, Inbound, LogRing, Stats, StatsSnapshot};
use crate::sandbox;

/// Everything a [`RemoteInstrument`] needs.
pub struct RemoteConfig {
    /// The daemon's name for the instrument.
    pub id: Ident,
    /// What kind of instrument it is.
    pub kind: InstrumentKind,
    /// The admitted driver.
    pub driver: Arc<AdmittedDriver>,
    /// How to start it.
    pub spawn: SpawnSpec,
    /// The links the host holds for it.
    pub links: LinkSet,
    /// Operator settings passed at `open`.
    pub settings: BTreeMap<String, String>,
    /// The bounds.
    pub limits: Limits,
    /// The safety table for writes.
    pub write_check: Box<dyn WriteCheck>,
    /// The time source for health.
    pub clock: Arc<dyn Clock>,
}

impl RemoteConfig {
    /// A configuration with default limits, no settings, no writes allowed
    /// and the system clock.
    pub fn new(
        id: Ident,
        kind: InstrumentKind,
        driver: Arc<AdmittedDriver>,
        spawn: SpawnSpec,
        links: LinkSet,
    ) -> Self {
        Self {
            id,
            kind,
            driver,
            spawn,
            links,
            settings: BTreeMap::new(),
            limits: Limits::default(),
            write_check: Box::new(crate::broker::DenyAllWrites),
            clock: Arc::new(SystemClock),
        }
    }
}

/// Where the driver is in its life, for the inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteState {
    /// Not started yet.
    Starting,
    /// Running and open.
    Serving,
    /// Down, to be restarted after the back-off.
    Restarting,
    /// Not restarted: a refusal that retrying cannot fix.
    Withheld(String),
    /// Closed by the host.
    Closed,
}

/// Why a start failed.
#[derive(Debug)]
enum StartError {
    Spawn(std::io::Error),
    Call(CallError),
    /// The driver answered `hello` as another driver or version, or with a
    /// protocol major we do not speak.
    WrongDriver,
    /// `describe` was not the admitted manifest, byte for byte.
    ManifestDiffers,
    /// No second seccomp filter after `hello`.
    NoStage2,
    /// `probe` did not say present.
    Probe(ProbeResult, Option<String>),
    /// The driver answered with an error.
    Driver(WireError),
    /// A reply of the wrong kind.
    WrongReply,
    /// `open` gave another instrument id than the one asked for.
    WrongInstrument,
}

impl StartError {
    /// A refusal that no retry will fix.
    fn permanent(&self) -> Option<String> {
        match self {
            StartError::WrongDriver => Some("the driver is not the admitted one".into()),
            StartError::ManifestDiffers => {
                Some("the driver's manifest is not the admitted one".into())
            }
            StartError::NoStage2 => Some("the driver did not install its second sandbox".into()),
            StartError::Probe(ProbeResult::Unsupported, _) => {
                Some("the driver does not support this instrument".into())
            }
            StartError::WrongInstrument => Some("the driver opened another instrument".into()),
            _ => None,
        }
    }

    fn into_error(self) -> InstrumentError {
        let refused = |why: &str| InstrumentError::Rejected(WorldText::new(why, 160));
        match self {
            StartError::Spawn(e) => {
                InstrumentError::Io(format!("cannot start the driver: {}", e.kind()))
            }
            StartError::Call(c) => call_error(&c),
            StartError::Probe(ProbeResult::Absent, reason) => InstrumentError::Absent(bounded(
                reason.as_deref().unwrap_or("probe found nothing"),
                160,
            )),
            StartError::Driver(e) => e.into(),
            other => match other.permanent() {
                Some(why) => refused(&why),
                None => InstrumentError::Malformed(WorldText::new("unexpected reply", 64)),
            },
        }
    }
}

impl From<CallError> for StartError {
    fn from(e: CallError) -> Self {
        StartError::Call(e)
    }
}

/// `text` cut to at most `max` bytes at a character boundary. Outside text:
/// it stays data, and is only ever put in an error message.
fn bounded(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn call_error(e: &CallError) -> InstrumentError {
    match e {
        CallError::Timeout { waited_ms } => InstrumentError::Timeout {
            waited_ms: *waited_ms,
        },
        CallError::Exited => InstrumentError::Io("the driver exited".into()),
        CallError::QueueFull => InstrumentError::Io("the queue to the driver is full".into()),
        CallError::Fault(why) => InstrumentError::Malformed(WorldText::new(why, 160)),
        CallError::TooManyRefusals => InstrumentError::Rejected(WorldText::new(
            "three writes were refused: the instrument is withheld",
            160,
        )),
    }
}

/// Everything an exchange needs besides the process.
struct Parts<'a> {
    links: &'a mut LinkSet,
    driver: &'a AdmittedDriver,
    check: &'a dyn WriteCheck,
    stats: &'a Stats,
    pending: &'a mut VecDeque<Observation>,
    refusals: &'a mut u32,
    limits: &'a Limits,
    id: &'a Ident,
}

/// Whether an observation passes the admitted manifest: the channel is
/// declared (as `<instrument>/<channel>`), the quantity and unit are the
/// declared ones, the value is inside the declared range and the text is
/// bounded.
fn observation_ok(driver: &AdmittedDriver, id: &Ident, o: &Observation) -> bool {
    let Some(channel) = o
        .source_id
        .as_str()
        .strip_prefix(id.as_str())
        .and_then(|r| r.strip_prefix('/'))
    else {
        return false;
    };
    let Some(decl) = driver.manifest.channel(channel) else {
        return false;
    };
    if !decl.accepts(&o.quantity, o.unit.as_ref(), o.value.as_f64()) {
        return false;
    }
    o.provenance.broker.len() <= sawbones_instrument::RAW_TEXT_MAX_BYTES
}

enum Step {
    Idle,
    Reply(u64, Reply),
}

/// Files one inbound item: observations and link calls are handled here.
fn service_one(
    proc: &mut DriverProcess,
    p: &mut Parts<'_>,
    wait: Duration,
    running_invoke: Option<u64>,
) -> Result<Step, CallError> {
    use sawbones_driver_protocol::DriverFrame as F;
    let Some(item) = proc.recv(wait) else {
        return Ok(Step::Idle);
    };
    match item {
        Inbound::Eof => Err(CallError::Exited),
        Inbound::Fault(why) => Err(CallError::Fault(why)),
        Inbound::Frame(frame) => match *frame {
            F::Reply { id, body } => Ok(Step::Reply(id, body)),
            F::Bye { .. } => Err(CallError::Exited),
            F::Log { .. } => Ok(Step::Idle),
            F::Observations { observations } => {
                for o in observations {
                    if observation_ok(p.driver, p.id, &o)
                        && p.pending.len() < p.limits.pending_observations
                    {
                        p.pending.push_back(o);
                    } else {
                        Stats::bump(&p.stats.dropped_observations);
                    }
                }
                Ok(Step::Idle)
            }
            F::LinkCall {
                call,
                link,
                invoke,
                request,
            } => {
                let (result, refused) = p.links.handle_call(
                    &p.driver.manifest,
                    p.check,
                    running_invoke,
                    &link,
                    invoke,
                    &request,
                );
                if refused {
                    Stats::bump(&p.stats.refused_writes);
                    *p.refusals += 1;
                }
                // A full queue means the driver is not reading; it will miss
                // its own deadline.
                let _ = proc.send_link_result(call, result);
                if *p.refusals >= 3 {
                    Err(CallError::TooManyRefusals)
                } else {
                    Ok(Step::Idle)
                }
            }
        },
    }
}

/// Sends a request and waits for its reply, forwarding link bytes and
/// serving link calls meanwhile.
fn exchange(
    proc: &mut DriverProcess,
    p: &mut Parts<'_>,
    body: Request,
    deadline: Duration,
    bind_invoke: bool,
) -> Result<Reply, CallError> {
    let id = proc.send_request(body, deadline)?;
    let running = bind_invoke.then_some(id);
    let end = Instant::now() + deadline;
    loop {
        let pumped = p.links.pump();
        Stats::bump_by(&p.stats.link_errors, pumped.errors);
        for (name, data) in pumped.data {
            proc.send_link_data(&name, &data);
        }
        let now = Instant::now();
        if now >= end {
            return Err(CallError::Timeout {
                waited_ms: u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            });
        }
        let slice = (end - now).min(Duration::from_millis(2));
        if let Step::Reply(rid, body) = service_one(proc, p, slice, running)? {
            return if rid == id {
                Ok(body)
            } else {
                Err(CallError::Fault("reply to an unknown request id".into()))
            };
        }
    }
}

/// A driver as an [`Instrument`] and [`Configurable`].
pub struct RemoteInstrument {
    id: Ident,
    kind: InstrumentKind,
    driver: Arc<AdmittedDriver>,
    spawn: SpawnSpec,
    links: LinkSet,
    settings: BTreeMap<String, String>,
    limits: Limits,
    check: Box<dyn WriteCheck>,
    clock: Arc<dyn Clock>,
    counters: HealthCounters,
    stats: Arc<Stats>,
    log: Arc<LogRing>,
    proc: Option<DriverProcess>,
    identity: Option<Identity>,
    pinned: Option<Identity>,
    refused: Option<Identity>,
    pending: VecDeque<Observation>,
    dial: Option<String>,
    refusals: u32,
    withheld: Option<String>,
    closed: bool,
    backoff: Duration,
    not_before: Option<Instant>,
}

impl RemoteInstrument {
    /// Builds the instrument. Nothing is started until the host calls
    /// `identify`, as with any reader.
    pub fn new(config: RemoteConfig) -> Result<Self, InstrumentError> {
        sawbones_instrument::vocab::check_instrument_id(&config.id)?;
        let backoff = config.limits.restart_floor;
        Ok(Self {
            id: config.id,
            kind: config.kind,
            driver: config.driver,
            spawn: config.spawn,
            links: config.links,
            settings: config.settings,
            limits: config.limits,
            check: config.write_check,
            clock: config.clock,
            counters: HealthCounters::new(),
            stats: Arc::new(Stats::default()),
            log: Arc::new(LogRing::default()),
            proc: None,
            identity: None,
            pinned: None,
            refused: None,
            pending: VecDeque::new(),
            dial: None,
            refusals: 0,
            withheld: None,
            closed: false,
            backoff,
            not_before: None,
        })
    }

    /// The counters that outlive any one process.
    pub fn stats(&self) -> StatsSnapshot {
        self.stats.snapshot()
    }

    /// Where the driver is in its life.
    pub fn state(&self) -> RemoteState {
        if self.closed {
            RemoteState::Closed
        } else if let Some(why) = &self.withheld {
            RemoteState::Withheld(why.clone())
        } else if self.proc.is_some() {
            RemoteState::Serving
        } else if self.not_before.is_some() {
            RemoteState::Restarting
        } else {
            RemoteState::Starting
        }
    }

    /// The effect class of the function the instrument reported at its last
    /// successful read, taken from the admitted manifest's `function`
    /// setting (never from the driver's own word for a class). `None` when
    /// the driver did not report one, the last read failed, or the name is
    /// not a value of the setting: unknown, which the host treats as the most
    /// restricted case.
    pub fn dial_effect(&self) -> Option<ConfigEffect> {
        let function = self.dial.as_deref()?;
        self.driver.manifest.setting_effect("function", function)
    }

    /// The running process id, if any.
    pub fn pid(&self) -> Option<u32> {
        self.proc.as_ref().map(DriverProcess::pid)
    }

    /// The driver's stderr and log lines: outside text, data and never
    /// instructions.
    pub fn log_lines(&self) -> Vec<String> {
        self.log.lines()
    }

    /// Asks the driver to stop within the close deadline, then kills it.
    /// The instrument serves nothing afterwards.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        if self.proc.is_some() {
            let deadline = self.limits.close_deadline;
            let _ = self.rpc(Request::Close {}, deadline, false);
        }
        if let Some(mut proc) = self.proc.take() {
            proc.kill();
        }
        self.closed = true;
    }

    /// Detaches the instrument: close, then drop.
    pub fn detach(mut self) {
        self.close();
    }

    /// Asks the driver to stream these channels at most `max_rate_hz` times a
    /// second. The observations are checked against the manifest and arrive
    /// with the next polls.
    pub fn subscribe(
        &mut self,
        channels: Vec<Ident>,
        max_rate_hz: u32,
    ) -> Result<(), InstrumentError> {
        self.ensure_running()?;
        let deadline = self.limits.request_deadline;
        match self.rpc(
            Request::Subscribe {
                channels,
                max_rate_hz,
            },
            deadline,
            false,
        ) {
            Ok(Reply::Subscribe {}) => Ok(()),
            Ok(Reply::Error { error }) => Err(error.into()),
            Ok(_) => Err(self.fail(CallError::Fault("wrong reply to subscribe".into()))),
            Err(e) => Err(self.fail(e)),
        }
    }

    fn schedule_restart(&mut self) {
        self.not_before = Some(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(self.limits.restart_cap);
    }

    /// One exchange with the running process.
    fn rpc(
        &mut self,
        body: Request,
        deadline: Duration,
        bind_invoke: bool,
    ) -> Result<Reply, CallError> {
        let Some(proc) = self.proc.as_mut() else {
            return Err(CallError::Exited);
        };
        let mut parts = Parts {
            links: &mut self.links,
            driver: &self.driver,
            check: self.check.as_ref(),
            stats: &self.stats,
            pending: &mut self.pending,
            refusals: &mut self.refusals,
            limits: &self.limits,
            id: &self.id,
        };
        exchange(proc, &mut parts, body, deadline, bind_invoke)
    }

    /// Serves what the driver sent between calls: events, link calls.
    fn drain_events(&mut self) -> Result<(), CallError> {
        let Some(proc) = self.proc.as_mut() else {
            return Err(CallError::Exited);
        };
        let mut parts = Parts {
            links: &mut self.links,
            driver: &self.driver,
            check: self.check.as_ref(),
            stats: &self.stats,
            pending: &mut self.pending,
            refusals: &mut self.refusals,
            limits: &self.limits,
            id: &self.id,
        };
        for _ in 0..64 {
            let pumped = parts.links.pump();
            for (name, data) in pumped.data {
                proc.send_link_data(&name, &data);
            }
            match service_one(proc, &mut parts, Duration::ZERO, None)? {
                Step::Idle => {}
                Step::Reply(..) => {
                    return Err(CallError::Fault("reply with no request".into()));
                }
            }
        }
        Ok(())
    }

    /// A process-level fault: count it, kill the process, schedule the
    /// restart. A driver that earned three refusals stays withheld.
    fn fail(&mut self, e: CallError) -> InstrumentError {
        if let Some(mut proc) = self.proc.take() {
            proc.kill();
        }
        self.identity = None;
        self.pending.clear();
        if e == CallError::TooManyRefusals {
            self.withheld = Some("three writes were refused".into());
        } else {
            self.schedule_restart();
        }
        let err = match &e {
            // Say what the driver last wrote to stderr: outside text, bounded.
            CallError::Exited => InstrumentError::Io(self.exit_detail()),
            other => call_error(other),
        };
        self.counters.record_error(&err);
        err
    }

    /// "the driver exited", with the last line it wrote to stderr if one
    /// arrives within a moment.
    fn exit_detail(&self) -> String {
        for _ in 0..5 {
            if let Some(line) = self.log.lines().last() {
                return format!("the driver exited: {}", bounded(line, 120));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        "the driver exited".to_owned()
    }

    /// A refusal that no retry will fix: kill the process and keep the
    /// instrument withheld.
    fn withhold(&mut self, why: String) -> InstrumentError {
        if let Some(mut proc) = self.proc.take() {
            proc.kill();
        }
        self.identity = None;
        self.withheld = Some(why.clone());
        let err = InstrumentError::Rejected(WorldText::new(&why, 160));
        self.counters.record_error(&err);
        err
    }

    fn ensure_running(&mut self) -> Result<(), InstrumentError> {
        if self.closed {
            return Err(InstrumentError::Io("the instrument is detached".into()));
        }
        if let Some(why) = &self.withheld {
            let err = InstrumentError::Rejected(WorldText::new(&format!("withheld: {why}"), 160));
            self.counters.record_error(&err);
            return Err(err);
        }
        if let Some(proc) = self.proc.as_mut() {
            if proc.exited() {
                return Err(self.fail(CallError::Exited));
            }
            return Ok(());
        }
        if self.not_before.is_some_and(|t| Instant::now() < t) {
            return Err(InstrumentError::Io("the driver is restarting".into()));
        }
        let restart = self.stats.starts.load(std::sync::atomic::Ordering::Relaxed) > 0;
        match self.start() {
            Ok((proc, identity)) => {
                if restart {
                    Stats::bump(&self.stats.restarts);
                }
                match &self.pinned {
                    None => self.pinned = Some(identity.clone()),
                    Some(first) if !first.same_instrument(&identity) => {
                        // The restarted driver is another instrument, or the
                        // same one reflashed: withhold, show what it gave.
                        let mut proc = proc;
                        proc.kill();
                        self.refused = Some(identity);
                        self.withheld = Some("the identity changed since the first open".into());
                        let err = InstrumentError::IdentityChanged;
                        self.counters.record_error(&err);
                        return Err(err);
                    }
                    Some(_) => {}
                }
                self.proc = Some(proc);
                self.identity = Some(identity);
                self.not_before = None;
                Ok(())
            }
            Err(e) => {
                if let Some(why) = e.permanent() {
                    return Err(self.withhold(why));
                }
                self.schedule_restart();
                let err = e.into_error();
                self.counters.record_error(&err);
                Err(err)
            }
        }
    }

    /// Spawns and runs the start-up sequence. The process is killed on any
    /// failure (dropped).
    fn start(&mut self) -> Result<(DriverProcess, Identity), StartError> {
        let mut proc = DriverProcess::spawn(
            &self.spawn,
            &self.driver.name,
            &self.driver.sealed,
            &self.limits,
            Arc::clone(&self.stats),
            Arc::clone(&self.log),
        )
        .map_err(StartError::Spawn)?;
        let deadline = self.limits.startup_deadline;
        let mut parts = Parts {
            links: &mut self.links,
            driver: &self.driver,
            check: self.check.as_ref(),
            stats: &self.stats,
            pending: &mut self.pending,
            refusals: &mut self.refusals,
            limits: &self.limits,
            id: &self.id,
        };
        // hello
        match exchange(
            &mut proc,
            &mut parts,
            Request::Hello {
                versions: vec![Version::CURRENT],
            },
            deadline,
            false,
        )? {
            Reply::Hello {
                version,
                driver_name,
                driver_version,
                ..
            } => {
                if version.major != PROTOCOL_MAJOR
                    || driver_name != parts.driver.name
                    || driver_version != parts.driver.version
                {
                    return Err(StartError::WrongDriver);
                }
            }
            Reply::Error { error } => return Err(StartError::Driver(error)),
            _ => return Err(StartError::WrongReply),
        }
        if parts.limits.require_stage2 && !sandbox::stage2_active(proc.pid()) {
            return Err(StartError::NoStage2);
        }
        // describe: byte for byte the admitted manifest
        match exchange(&mut proc, &mut parts, Request::Describe {}, deadline, false)? {
            Reply::Describe { manifest } => {
                if manifest.as_bytes() != parts.driver.manifest_bytes.as_slice() {
                    return Err(StartError::ManifestDiffers);
                }
            }
            Reply::Error { error } => return Err(StartError::Driver(error)),
            _ => return Err(StartError::WrongReply),
        }
        let specs: Vec<LinkSpec> = parts.links.specs();
        // probe
        match exchange(
            &mut proc,
            &mut parts,
            Request::Probe {
                links: specs.clone(),
            },
            deadline,
            false,
        )? {
            Reply::Probe {
                result: ProbeResult::Present,
                ..
            } => {}
            Reply::Probe { result, reason } => return Err(StartError::Probe(result, reason)),
            Reply::Error { error } => return Err(StartError::Driver(error)),
            _ => return Err(StartError::WrongReply),
        }
        // open
        let instrument_id = parts.id.clone();
        match exchange(
            &mut proc,
            &mut parts,
            Request::Open {
                instrument_id,
                links: specs,
                settings: self.settings.clone(),
            },
            deadline,
            false,
        )? {
            Reply::Open { identity } => {
                if identity.instrument_id != *parts.id {
                    return Err(StartError::WrongInstrument);
                }
                Ok((proc, identity))
            }
            Reply::Error { error } => Err(StartError::Driver(error)),
            _ => Err(StartError::WrongReply),
        }
    }

    /// A driver-reported error: the process stays unless health says faulted.
    fn driver_error(&mut self, e: InstrumentError) -> InstrumentError {
        self.counters.record_error(&e);
        if self.counters.health().state == sawbones_instrument::HealthState::Faulted
            && !self.counters.health().identity_changed
        {
            if let Some(mut proc) = self.proc.take() {
                proc.kill();
            }
            self.identity = None;
            self.pending.clear();
            self.schedule_restart();
        }
        e
    }
}

impl Instrument for RemoteInstrument {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        self.kind
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        self.ensure_running()?;
        self.counters.record_quiet();
        self.identity
            .clone()
            .ok_or_else(|| InstrumentError::Io("the driver is not open".into()))
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        // Unknown until a read succeeds: a failed poll never leaves an old
        // dial position standing.
        self.dial = None;
        self.ensure_running()?;
        if let Err(e) = self.drain_events() {
            return Err(self.fail(e));
        }
        let deadline = self.limits.request_deadline;
        let reply = match self.rpc(Request::Read {}, deadline, false) {
            Ok(r) => r,
            Err(e) => return Err(self.fail(e)),
        };
        match reply {
            Reply::Read { observations, dial } => {
                self.dial = dial;
                let mut kept = Vec::with_capacity(observations.len());
                let mut dropped = 0u64;
                for o in observations {
                    if observation_ok(&self.driver, &self.id, &o) {
                        kept.push(o);
                    } else {
                        dropped += 1;
                    }
                }
                kept.extend(self.pending.drain(..));
                if dropped > 0 {
                    self.stats
                        .dropped_observations
                        .fetch_add(dropped, std::sync::atomic::Ordering::Relaxed);
                    let why = InstrumentError::Malformed(WorldText::new(
                        "an observation failed the manifest check and was dropped",
                        96,
                    ));
                    if kept.is_empty() {
                        return Err(self.driver_error(why));
                    }
                    self.counters.record_partial(self.clock.now(), &why);
                } else {
                    self.counters.record_ok(self.clock.now());
                    self.backoff = self.limits.restart_floor;
                }
                Ok(kept)
            }
            Reply::Error { error } => Err(self.driver_error(error.into())),
            _ => Err(self.fail(CallError::Fault("wrong reply to read".into()))),
        }
    }

    fn health(&self) -> Health {
        self.counters.health()
    }

    fn refused_identity(&self) -> Option<Identity> {
        self.refused.clone()
    }
}

impl Configurable for RemoteInstrument {
    /// The class comes from the admitted manifest, never from the driver.
    fn effect_of(&self, change: &ConfigChange) -> Result<ConfigEffect, InstrumentError> {
        self.driver
            .manifest
            .setting_effect(change.setting.as_str(), change.value.as_str())
            .ok_or(InstrumentError::Unsupported(
                "the setting or value is not in the driver's manifest",
            ))
    }

    fn configure(&mut self, change: &ConfigChange) -> Result<ConfigOutcome, InstrumentError> {
        let effect = self.effect_of(change)?;
        self.ensure_running()?;
        if let Err(e) = self.drain_events() {
            return Err(self.fail(e));
        }
        let deadline = self.limits.request_deadline;
        let reply = match self.rpc(
            Request::Invoke {
                change: change.clone(),
            },
            deadline,
            true,
        ) {
            Ok(r) => r,
            Err(e) => return Err(self.fail(e)),
        };
        match reply {
            Reply::Invoke { outcome } => {
                // The driver cannot lower the class or change the request.
                if outcome.change != *change || outcome.effect != effect {
                    return Err(self.driver_error(InstrumentError::Malformed(WorldText::new(
                        "the driver's outcome does not match the request and the manifest",
                        96,
                    ))));
                }
                self.counters.record_ok(self.clock.now());
                Ok(outcome)
            }
            Reply::Error { error } => Err(self.driver_error(error.into())),
            _ => Err(self.fail(CallError::Fault("wrong reply to invoke".into()))),
        }
    }
}

impl Drop for RemoteInstrument {
    fn drop(&mut self) {
        self.close();
    }
}
