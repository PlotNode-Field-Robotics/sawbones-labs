//! # sawbones-driver-sdk: PROVISIONAL
//!
//! Write an instrument driver in Rust (`docs/driver-contract.md`, #534). You
//! implement the existing [`Instrument`] (and optionally [`Configurable`])
//! traits and call [`run`]; the SDK serves the driver protocol over stdin and
//! stdout.
//!
//! The driver never touches a device. The daemon holds every device and the
//! driver gets bytes: a [`ProtocolLink`] implements `sawbones_instrument`'s
//! [`Link`] and [`ListenLink`], so an existing reader that takes a link works
//! unchanged. Reads return the bytes the daemon sent as `link_data`. A
//! write is turned into a `link_call` naming a frame on the manifest's write
//! list (the bytes must be exactly what a frame would produce); the daemon
//! builds the real bytes itself, checks them, and may refuse.
//!
//! After start-up the SDK installs the stage-2 seccomp allow-list
//! ([`sandbox`]) unless [`DriverConfig::stage2`] is false (tests only).

#![forbid(unsafe_code)]

pub mod sandbox;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use sawbones_driver_protocol::{
    read_frame, write_frame, DriverFrame, HostFrame, LinkRequest, LinkResult, LinkSpec, Manifest,
    ProbeResult, Reply, Request, Version, WireError, MAX_FRAME_BYTES, PROTOCOL_MAJOR,
};
use sawbones_instrument::{Configurable, Instrument, InstrumentError, Link, ListenLink};
use sawbones_reading::{Ident, Observation};

pub use sawbones_driver_protocol as protocol;

/// How long a link write waits for the daemon's answer.
const LINK_CALL_WAIT: Duration = Duration::from_secs(5);

/// A configurable instrument that also says where its dial is: a meter whose
/// settings mean different things in different functions. The SDK sends the
/// answer with every `read` reply.
pub trait DialReporting: Configurable {
    /// The value of the manifest setting `function` the instrument was in at
    /// its last successful poll, or `None` when that is not known.
    fn dial(&self) -> Option<String>;
}

/// A running instrument, plain or configurable.
pub enum Device {
    /// An instrument with no settings to change.
    Plain(Box<dyn Instrument>),
    /// An instrument whose own settings can be changed through `invoke`.
    Configurable(Box<dyn Configurable>),
    /// A configurable instrument that reports its dial ([`DialReporting`]).
    Dialed(Box<dyn DialReporting>),
}

impl Device {
    fn instrument(&mut self) -> &mut dyn Instrument {
        match self {
            Device::Plain(i) => &mut **i,
            Device::Configurable(c) => &mut **c,
            Device::Dialed(c) => &mut **c,
        }
    }

    /// `None` for an instrument with no settings.
    fn configure(
        &mut self,
        change: &sawbones_instrument::ConfigChange,
    ) -> Option<Result<sawbones_instrument::ConfigOutcome, InstrumentError>> {
        match self {
            Device::Plain(_) => None,
            Device::Configurable(c) => Some(c.configure(change)),
            Device::Dialed(c) => Some(c.configure(change)),
        }
    }

    fn dial(&self) -> Option<String> {
        match self {
            Device::Dialed(c) => c.dial(),
            Device::Plain(_) | Device::Configurable(_) => None,
        }
    }
}

/// What a driver gets at `open`.
pub struct OpenContext {
    /// The daemon's name for the instrument.
    pub instrument_id: Ident,
    /// Operator settings.
    pub settings: BTreeMap<String, String>,
    /// The links the daemon holds.
    pub links: Links,
}

/// The links offered at `open`, to take by name.
pub struct Links {
    specs: Vec<LinkSpec>,
    hub: Rc<RefCell<Hub>>,
    manifest: Rc<Manifest>,
}

impl Links {
    /// The link specs, as the daemon gave them.
    pub fn specs(&self) -> &[LinkSpec] {
        &self.specs
    }

    /// A link by name, for a reader that writes (`serial`). `None` if there
    /// is no such link or it cannot be written.
    pub fn serial(&self, name: &str) -> Option<ProtocolLink> {
        let spec = self.specs.iter().find(|s| s.name == name)?;
        (spec.kind == sawbones_driver_protocol::LinkKind::Serial).then(|| self.make(name))
    }

    /// A link by name, for a listen-only reader: it can only be read.
    pub fn listen(&self, name: &str) -> Option<ProtocolListenLink> {
        let spec = self.specs.iter().find(|s| s.name == name)?;
        matches!(
            spec.kind,
            sawbones_driver_protocol::LinkKind::SerialListen
                | sawbones_driver_protocol::LinkKind::Serial
        )
        .then(|| ProtocolListenLink(self.make(name)))
    }

    fn make(&self, name: &str) -> ProtocolLink {
        ProtocolLink {
            name: name.to_owned(),
            hub: Rc::clone(&self.hub),
            manifest: Rc::clone(&self.manifest),
        }
    }
}

/// A [`Link`] backed by the protocol: reads are the daemon's `link_data`,
/// writes are `link_call`s.
pub struct ProtocolLink {
    name: String,
    hub: Rc<RefCell<Hub>>,
    manifest: Rc<Manifest>,
}

impl ListenLink for ProtocolLink {
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut hub = self.hub.borrow_mut();
            if let Some(queue) = hub.link_buf.get_mut(&self.name) {
                if !queue.is_empty() {
                    let n = buf.len().min(queue.len());
                    for (slot, byte) in buf.iter_mut().zip(queue.drain(..n)) {
                        *slot = byte;
                    }
                    return Ok(n);
                }
            }
            let now = Instant::now();
            if hub.closed {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            if now >= deadline {
                return Ok(0);
            }
            hub.pump(deadline - now);
        }
    }
}

impl Link for ProtocolLink {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let (frame, args) = self
            .manifest
            .writes
            .iter()
            .find_map(|w| w.parse(bytes).map(|a| (w.name.clone(), a)))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "bytes are not a frame on the manifest's write list",
                )
            })?;
        let call = {
            let mut hub = self.hub.borrow_mut();
            let call = hub.next_call;
            hub.next_call += 1;
            let invoke = hub.running_invoke;
            hub.send(&DriverFrame::LinkCall {
                call,
                link: self.name.clone(),
                invoke,
                request: LinkRequest::Write { frame, args },
            })?;
            call
        };
        let deadline = Instant::now() + LINK_CALL_WAIT;
        loop {
            let mut hub = self.hub.borrow_mut();
            if let Some(result) = hub.results.remove(&call) {
                return match result {
                    LinkResult::Written => Ok(()),
                    LinkResult::Refused { reason } => {
                        Err(io::Error::new(io::ErrorKind::PermissionDenied, reason))
                    }
                    LinkResult::Failed { reason } => Err(io::Error::other(reason)),
                    LinkResult::Data { .. } => Err(io::ErrorKind::InvalidData.into()),
                };
            }
            let now = Instant::now();
            if hub.closed {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            if now >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            hub.pump(deadline - now);
        }
    }
}

/// A listen-only view of a link: it has no write method.
pub struct ProtocolListenLink(ProtocolLink);

impl ListenLink for ProtocolListenLink {
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.0.read(buf, timeout)
    }
}

enum Inbound {
    Frame(Box<HostFrame>),
    End,
    Fault,
}

/// The shared state between the serve loop and the links. One thread uses
/// it; the reader thread only feeds the channel.
struct Hub {
    rx: Receiver<Inbound>,
    link_buf: HashMap<String, VecDeque<u8>>,
    results: HashMap<u64, LinkResult>,
    requests: VecDeque<(u64, u32, Request)>,
    next_call: u64,
    running_invoke: Option<u64>,
    closed: bool,
}

impl Hub {
    fn send(&mut self, frame: &DriverFrame) -> io::Result<()> {
        let mut out = io::stdout().lock();
        write_frame(&mut out, frame).map_err(|e| match e {
            sawbones_driver_protocol::FrameError::Io(e) => e,
            other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
        })
    }

    /// Waits up to `wait` for one frame from the daemon and files it.
    fn pump(&mut self, wait: Duration) {
        match self.rx.recv_timeout(wait) {
            Ok(Inbound::Frame(frame)) => match *frame {
                HostFrame::Request {
                    id,
                    deadline_ms,
                    body,
                } => self.requests.push_back((id, deadline_ms, body)),
                HostFrame::LinkData { link, data } => {
                    let queue = self.link_buf.entry(link).or_default();
                    // Bounded: the daemon's own queue is bounded too.
                    if queue.len() + data.0.len() <= 4 * MAX_FRAME_BYTES {
                        queue.extend(data.0);
                    }
                }
                HostFrame::LinkResult { call, result } => {
                    self.results.insert(call, result);
                }
            },
            Ok(Inbound::End | Inbound::Fault) | Err(RecvTimeoutError::Disconnected) => {
                self.closed = true;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// A driver: what to do at `probe` and `open`.
pub trait Driver {
    /// A cheap check with no side effects on the device. The default says
    /// present.
    fn probe(&mut self, _links: &[LinkSpec]) -> (ProbeResult, Option<String>) {
        (ProbeResult::Present, None)
    }

    /// Builds the instrument for `ctx`.
    fn open(&mut self, ctx: OpenContext) -> Result<Device, InstrumentError>;
}

/// What [`run`] needs.
pub struct DriverConfig {
    /// The manifest JSON, exactly as admitted. `describe` answers with these
    /// bytes, and the daemon refuses any difference.
    pub manifest: String,
    /// Install the stage-2 seccomp allow-list after start-up. True for every
    /// real driver; a test of the daemon's check turns it off.
    pub stage2: bool,
}

/// Why [`run`] returned an error.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The manifest is not valid.
    #[error("manifest: {0}")]
    Manifest(#[from] sawbones_driver_protocol::ManifestError),
    /// The sandbox could not be installed.
    #[error("sandbox: {0}")]
    Sandbox(#[from] sandbox::SandboxError),
}

/// Serves the protocol on stdin and stdout until the daemon sends `close` or
/// closes the pipe. Returns `Ok` on either.
pub fn run<D: Driver>(config: DriverConfig, mut driver: D) -> Result<(), RunError> {
    let manifest = Rc::new(Manifest::parse(config.manifest.as_bytes())?);
    let (tx, rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("saw-driver-stdin".into())
        .spawn(move || {
            // Tell the main thread this one is past its own start-up system
            // calls (naming the thread, signal stack): the filter goes on
            // only after that, or the new thread could be killed by it.
            let _ = ready_tx.send(());
            let mut stdin = io::stdin().lock();
            loop {
                let msg = match read_frame::<_, HostFrame>(&mut stdin) {
                    Ok(Some(f)) => Inbound::Frame(Box::new(f)),
                    Ok(None) => Inbound::End,
                    Err(_) => Inbound::Fault,
                };
                let last = !matches!(msg, Inbound::Frame(_));
                if tx.send(msg).is_err() || last {
                    break;
                }
            }
        });
    if spawned.is_err() {
        return Err(RunError::Sandbox(sandbox::SandboxError(
            "could not start the reader thread".into(),
        )));
    }
    if ready_rx.recv_timeout(Duration::from_secs(10)).is_err() {
        return Err(RunError::Sandbox(sandbox::SandboxError(
            "the reader thread did not start".into(),
        )));
    }
    if config.stage2 {
        sandbox::lock_down()?;
    }
    let hub = Rc::new(RefCell::new(Hub {
        rx,
        link_buf: HashMap::new(),
        results: HashMap::new(),
        requests: VecDeque::new(),
        next_call: 1,
        running_invoke: None,
        closed: false,
    }));
    let mut server = Server {
        hub,
        manifest,
        config,
        device: None,
        subscription: None,
    };
    server.serve(&mut driver);
    Ok(())
}

struct Subscription {
    channels: Vec<Ident>,
    period: Duration,
    next: Instant,
}

struct Server {
    hub: Rc<RefCell<Hub>>,
    manifest: Rc<Manifest>,
    config: DriverConfig,
    device: Option<Device>,
    subscription: Option<Subscription>,
}

impl Server {
    fn serve<D: Driver>(&mut self, driver: &mut D) {
        loop {
            let next = {
                let mut hub = self.hub.borrow_mut();
                if let Some(r) = hub.requests.pop_front() {
                    Some(r)
                } else if hub.closed {
                    return;
                } else {
                    let wait = self
                        .subscription
                        .as_ref()
                        .map_or(Duration::from_millis(200), |s| {
                            s.next.saturating_duration_since(Instant::now())
                        });
                    hub.pump(wait);
                    None
                }
            };
            match next {
                Some((id, _deadline_ms, body)) => {
                    let (reply, done) = self.handle(driver, id, body);
                    let sent = self
                        .hub
                        .borrow_mut()
                        .send(&DriverFrame::Reply { id, body: reply });
                    if sent.is_err() || done {
                        return;
                    }
                }
                None => self.stream(),
            }
        }
    }

    /// Emits subscribed observations when the period has passed.
    fn stream(&mut self) {
        let Some(sub) = self.subscription.as_mut() else {
            return;
        };
        if Instant::now() < sub.next {
            return;
        }
        sub.next = Instant::now() + sub.period;
        let channels = sub.channels.clone();
        let Some(device) = self.device.as_mut() else {
            return;
        };
        if let Ok(all) = device.instrument().poll() {
            let wanted: Vec<Observation> = all
                .into_iter()
                .filter(|o| {
                    o.source_id
                        .as_str()
                        .rsplit('/')
                        .next()
                        .is_some_and(|c| channels.iter().any(|w| w.as_str() == c))
                })
                .collect();
            if !wanted.is_empty() {
                let _ = self.hub.borrow_mut().send(&DriverFrame::Observations {
                    observations: wanted,
                });
            }
        }
    }

    fn handle<D: Driver>(&mut self, driver: &mut D, id: u64, body: Request) -> (Reply, bool) {
        let err = |e: &InstrumentError| Reply::Error {
            error: WireError::from(e),
        };
        let not_open = || Reply::Error {
            error: WireError::Io {
                detail: "no instrument is open".into(),
            },
        };
        match body {
            Request::Hello { versions } => {
                // Both sides speak minor 0 so far; when a minor 1 exists the
                // answer becomes the lower of the two minors.
                let chosen = versions
                    .iter()
                    .any(|v| v.major == PROTOCOL_MAJOR)
                    .then_some(Version::CURRENT);
                match chosen {
                    Some(version) => (
                        Reply::Hello {
                            version,
                            driver_name: self.manifest.driver.name.clone(),
                            driver_version: self.manifest.driver.version.clone(),
                            families: self
                                .manifest
                                .families
                                .iter()
                                .map(|f| f.model.clone())
                                .collect(),
                        },
                        false,
                    ),
                    None => (
                        Reply::Error {
                            error: WireError::Unsupported {
                                detail: "no common protocol major version".into(),
                            },
                        },
                        false,
                    ),
                }
            }
            Request::Probe { links } => {
                let (result, reason) = driver.probe(&links);
                (Reply::Probe { result, reason }, false)
            }
            Request::Open {
                instrument_id,
                links,
                settings,
            } => {
                let ctx = OpenContext {
                    instrument_id,
                    settings,
                    links: Links {
                        specs: links,
                        hub: Rc::clone(&self.hub),
                        manifest: Rc::clone(&self.manifest),
                    },
                };
                match driver.open(ctx) {
                    Ok(mut device) => match device.instrument().identify() {
                        Ok(identity) => {
                            self.device = Some(device);
                            (Reply::Open { identity }, false)
                        }
                        Err(e) => (err(&e), false),
                    },
                    Err(e) => (err(&e), false),
                }
            }
            Request::Describe {} => (
                Reply::Describe {
                    manifest: self.config.manifest.clone(),
                },
                false,
            ),
            Request::Read {} => match self.device.as_mut() {
                None => (not_open(), false),
                Some(d) => match d.instrument().poll() {
                    Ok(observations) => {
                        let dial = d.dial();
                        (Reply::Read { observations, dial }, false)
                    }
                    Err(e) => (err(&e), false),
                },
            },
            Request::Invoke { change } => match self.device.as_mut() {
                None => (not_open(), false),
                Some(d) => {
                    self.hub.borrow_mut().running_invoke = Some(id);
                    let result = d.configure(&change);
                    self.hub.borrow_mut().running_invoke = None;
                    match result {
                        Some(Ok(outcome)) => (Reply::Invoke { outcome }, false),
                        Some(Err(e)) => (err(&e), false),
                        None => (
                            err(&InstrumentError::Unsupported("instrument has no settings")),
                            false,
                        ),
                    }
                }
            },
            Request::Subscribe {
                channels,
                max_rate_hz,
            } => {
                let period = Duration::from_secs_f64(1.0 / f64::from(max_rate_hz.max(1)));
                self.subscription = Some(Subscription {
                    channels,
                    period,
                    next: Instant::now() + period,
                });
                (Reply::Subscribe {}, false)
            }
            Request::Health {} => match self.device.as_mut() {
                None => (not_open(), false),
                Some(d) => (
                    Reply::Health {
                        health: d.instrument().health(),
                    },
                    false,
                ),
            },
            Request::Close {} => (Reply::Close {}, true),
        }
    }
}

/// Flushes stdout; a driver calls it before exiting on its own.
pub fn flush() {
    let _ = io::stdout().flush();
}
