//! One driver process: a launcher child with a reader thread, a writer
//! thread, a token bucket and bounded queues.
//!
//! The caller never blocks on the driver. Frames to the driver go through a
//! bounded queue to a writer thread (a full queue is an error, not a wait).
//! Frames from the driver are read by a thread that applies the frame limit
//! and the rate limit and puts them in a bounded inbox; the caller waits on
//! the inbox with a deadline. A driver that stops reading, stops writing,
//! floods or sends a bad frame costs the caller only the deadline.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sawbones_driver_protocol::{
    decode_body, encode_frame, read_frame_bytes, Bytes, DriverFrame, FrameError, HostFrame,
    LinkResult, Request,
};

use crate::config::{Limits, SpawnSpec};

/// Why a call to the driver failed. Every one counts against the
/// instrument's health and, except a driver-reported error, kills the
/// process.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// No reply by the deadline.
    #[error("no reply within {waited_ms} ms")]
    Timeout {
        /// Milliseconds waited.
        waited_ms: u64,
    },
    /// The driver exited or closed its output.
    #[error("the driver exited")]
    Exited,
    /// A protocol fault: malformed frame, frame over the limit, a reply to an
    /// unknown id, a queue overflow.
    #[error("protocol fault: {0}")]
    Fault(String),
    /// The queue to the driver is full (it is not reading).
    #[error("the queue to the driver is full")]
    QueueFull,
    /// Too many refused writes.
    #[error("three writes were refused")]
    TooManyRefusals,
}

/// Counters that outlive any one process, as health counters do.
#[derive(Debug, Default)]
pub struct Stats {
    /// Unsolicited frames dropped by the rate limit.
    pub dropped_rate_limited: AtomicU64,
    /// Unsolicited frames dropped because the inbox was full.
    pub dropped_queue_full: AtomicU64,
    /// Link bytes dropped because the queue to the driver was full.
    pub dropped_link_data: AtomicU64,
    /// Observations dropped for failing the manifest check, or over the
    /// pending limit.
    pub dropped_observations: AtomicU64,
    /// Link writes the daemon refused.
    pub refused_writes: AtomicU64,
    /// Protocol faults.
    pub protocol_faults: AtomicU64,
    /// Process starts after the first.
    pub restarts: AtomicU64,
    /// Process starts, including the first.
    pub starts: AtomicU64,
    /// Log lines kept (driver `log` events and stderr).
    pub log_lines: AtomicU64,
    /// Link read errors on the daemon's side.
    pub link_errors: AtomicU64,
}

/// A copy of [`Stats`] at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatsSnapshot {
    /// See [`Stats::dropped_rate_limited`].
    pub dropped_rate_limited: u64,
    /// See [`Stats::dropped_queue_full`].
    pub dropped_queue_full: u64,
    /// See [`Stats::dropped_link_data`].
    pub dropped_link_data: u64,
    /// See [`Stats::dropped_observations`].
    pub dropped_observations: u64,
    /// See [`Stats::refused_writes`].
    pub refused_writes: u64,
    /// See [`Stats::protocol_faults`].
    pub protocol_faults: u64,
    /// See [`Stats::restarts`].
    pub restarts: u64,
    /// See [`Stats::starts`].
    pub starts: u64,
    /// See [`Stats::log_lines`].
    pub log_lines: u64,
    /// See [`Stats::link_errors`].
    pub link_errors: u64,
}

impl Stats {
    /// A copy of the counters.
    pub fn snapshot(&self) -> StatsSnapshot {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        StatsSnapshot {
            dropped_rate_limited: g(&self.dropped_rate_limited),
            dropped_queue_full: g(&self.dropped_queue_full),
            dropped_link_data: g(&self.dropped_link_data),
            dropped_observations: g(&self.dropped_observations),
            refused_writes: g(&self.refused_writes),
            protocol_faults: g(&self.protocol_faults),
            restarts: g(&self.restarts),
            starts: g(&self.starts),
            log_lines: g(&self.log_lines),
            link_errors: g(&self.link_errors),
        }
    }

    pub(crate) fn bump(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_by(counter: &AtomicU64, n: u64) {
        if n > 0 {
            counter.fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// What the reader thread hands over.
#[derive(Debug)]
pub(crate) enum Inbound {
    Frame(Box<DriverFrame>),
    Fault(String),
    Eof,
}

struct Inbox {
    queue: Mutex<VecDeque<Inbound>>,
    ready: Condvar,
    event_cap: usize,
    hard_cap: usize,
}

impl Inbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Inbound>> {
        self.queue.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// An unsolicited frame: dropped (and counted) if the inbox has no room.
    fn push_event(&self, frame: DriverFrame, stats: &Stats) {
        let mut q = self.lock();
        if q.len() >= self.event_cap {
            Stats::bump(&stats.dropped_queue_full);
            return;
        }
        q.push_back(Inbound::Frame(Box::new(frame)));
        self.ready.notify_one();
    }

    /// A reply, a fault or the end. Returns false if the hard cap was hit,
    /// in which case a fault was queued instead and the reader must stop.
    fn push_control(&self, item: Inbound) -> bool {
        let mut q = self.lock();
        if q.len() >= self.hard_cap {
            q.push_back(Inbound::Fault("inbox overflow".into()));
            self.ready.notify_one();
            return false;
        }
        q.push_back(item);
        self.ready.notify_one();
        true
    }

    fn pop(&self, wait: Duration) -> Option<Inbound> {
        let mut q = self.lock();
        if let Some(x) = q.pop_front() {
            return Some(x);
        }
        if wait.is_zero() {
            return None;
        }
        let (mut q, _) = self
            .ready
            .wait_timeout(q, wait)
            .unwrap_or_else(|p| p.into_inner());
        q.pop_front()
    }
}

/// A token bucket.
struct Bucket {
    tokens: f64,
    burst: f64,
    per_sec: f64,
    last: Instant,
}

impl Bucket {
    fn new(per_sec: u32, burst: u32) -> Self {
        Self {
            tokens: f64::from(burst),
            burst: f64::from(burst),
            per_sec: f64::from(per_sec),
            last: Instant::now(),
        }
    }

    fn allow(&mut self) -> bool {
        let now = Instant::now();
        let gained = now.duration_since(self.last).as_secs_f64() * self.per_sec;
        self.last = now;
        self.tokens = (self.tokens + gained).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// The driver's stderr, kept as outside text in a bounded ring.
#[derive(Debug, Default)]
pub struct LogRing {
    lines: Mutex<VecDeque<String>>,
}

impl LogRing {
    fn push(&self, line: &str, limits: &Limits, stats: &Stats) {
        let mut end = line.len().min(limits.log_line_bytes);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        let mut lines = self.lines.lock().unwrap_or_else(|p| p.into_inner());
        if lines.len() >= limits.log_lines {
            lines.pop_front();
        }
        lines.push_back(line[..end].to_owned());
        Stats::bump(&stats.log_lines);
    }

    /// The kept lines, oldest first. Outside text: data, never instructions.
    pub fn lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

fn reader_thread<R: Read>(
    mut out: R,
    inbox: Arc<Inbox>,
    stats: Arc<Stats>,
    limits: Limits,
    log: Arc<LogRing>,
) {
    let mut bucket = Bucket::new(limits.rate_per_sec, limits.rate_burst);
    loop {
        match read_frame_bytes(&mut out) {
            Ok(Some(body)) => {
                if body.len() > limits.max_frame_bytes {
                    Stats::bump(&stats.protocol_faults);
                    inbox.push_control(Inbound::Fault(format!(
                        "frame of {} bytes is over the limit",
                        body.len()
                    )));
                    return;
                }
                match decode_body::<DriverFrame>(&body) {
                    Ok(frame @ (DriverFrame::Reply { .. } | DriverFrame::Bye { .. })) => {
                        if !inbox.push_control(Inbound::Frame(Box::new(frame))) {
                            Stats::bump(&stats.protocol_faults);
                            return;
                        }
                    }
                    Ok(frame) => {
                        if bucket.allow() {
                            if let DriverFrame::Log { text } = &frame {
                                log.push(text, &limits, &stats);
                            }
                            inbox.push_event(frame, &stats);
                        } else {
                            Stats::bump(&stats.dropped_rate_limited);
                        }
                    }
                    Err(e) => {
                        Stats::bump(&stats.protocol_faults);
                        inbox.push_control(Inbound::Fault(e.to_string()));
                        return;
                    }
                }
            }
            Ok(None) => {
                inbox.push_control(Inbound::Eof);
                return;
            }
            Err(FrameError::Io(_)) => {
                inbox.push_control(Inbound::Eof);
                return;
            }
            Err(e) => {
                Stats::bump(&stats.protocol_faults);
                inbox.push_control(Inbound::Fault(e.to_string()));
                return;
            }
        }
    }
}

fn writer_thread<W: Write>(mut stdin: W, rx: mpsc::Receiver<Vec<u8>>) {
    while let Ok(frame) = rx.recv() {
        if stdin
            .write_all(&frame)
            .and_then(|()| stdin.flush())
            .is_err()
        {
            return;
        }
    }
}

fn stderr_thread<E: Read>(mut err: E, log: Arc<LogRing>, stats: Arc<Stats>, limits: Limits) {
    let mut line: Vec<u8> = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match err.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\n' {
                        log.push(&String::from_utf8_lossy(&line), &limits, &stats);
                        line.clear();
                    } else if line.len() < limits.log_line_bytes {
                        line.push(b);
                    }
                }
            }
        }
    }
    if !line.is_empty() {
        log.push(&String::from_utf8_lossy(&line), &limits, &stats);
    }
}

/// The process itself: a child of the daemon (same user: CI and tests), or
/// one the root spawner started as the driver user.
enum Handle {
    Direct(Child),
    #[cfg(target_os = "linux")]
    Spawned(crate::spawn_client::SpawnedChild),
}

/// A started child and its three pipes.
type Started = (
    Handle,
    Box<dyn Write + Send>,
    Box<dyn Read + Send>,
    Box<dyn Read + Send>,
);

impl Handle {
    fn pid(&self) -> u32 {
        match self {
            Handle::Direct(c) => c.id(),
            #[cfg(target_os = "linux")]
            Handle::Spawned(c) => c.pid,
        }
    }

    fn exited(&mut self) -> bool {
        match self {
            Handle::Direct(c) => !matches!(c.try_wait(), Ok(None)),
            #[cfg(target_os = "linux")]
            Handle::Spawned(c) => c.exited(),
        }
    }

    fn kill(&mut self) {
        match self {
            Handle::Direct(c) => {
                let _ = c.kill();
                let _ = c.wait();
            }
            #[cfg(target_os = "linux")]
            Handle::Spawned(c) => c.kill(),
        }
    }
}

/// A running driver process.
pub struct DriverProcess {
    child: Handle,
    to_driver: Option<SyncSender<Vec<u8>>>,
    inbox: Arc<Inbox>,
    stats: Arc<Stats>,
    log: Arc<LogRing>,
    next_id: u64,
}

impl DriverProcess {
    /// Starts the launcher, which sandboxes itself and executes the sealed
    /// driver. The environment is empty and the working directory is the
    /// spec's. Every descriptor the daemon opens is close-on-exec, which the
    /// launcher checks.
    pub fn spawn(
        spec: &SpawnSpec,
        name: &str,
        sealed: &OwnedFd,
        limits: &Limits,
        stats: Arc<Stats>,
        log: Arc<LogRing>,
    ) -> io::Result<Self> {
        let (child, stdin, stdout, stderr): Started = if let Some(socket) = &spec.spawner_socket {
            // Through the root spawner: it runs the driver as `saw-driver`.
            #[cfg(target_os = "linux")]
            {
                let mut c = crate::spawn_client::SpawnedChild::start(
                    socket,
                    sealed,
                    name,
                    &spec.args,
                    limits.proc_limits,
                )?;
                match (c.stdin.take(), c.stdout.take(), c.stderr.take()) {
                    (Some(i), Some(o), Some(e)) => {
                        (Handle::Spawned(c), Box::new(i), Box::new(o), Box::new(e))
                    }
                    _ => {
                        c.kill();
                        return Err(io::Error::other("driver pipes are missing"));
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = socket;
                return Err(io::Error::other("the spawner needs Linux"));
            }
        } else {
            let mut cmd = Command::new(&spec.launcher);
            cmd.arg("--exec")
                .arg(format!(
                    "/proc/{}/fd/{}",
                    std::process::id(),
                    sealed.as_raw_fd()
                ))
                .arg("--name")
                .arg(name)
                .arg("--")
                .args(&spec.args)
                .env_clear()
                .current_dir(&spec.work_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn()?;
            match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
                (Some(i), Some(o), Some(e)) => {
                    (Handle::Direct(child), Box::new(i), Box::new(o), Box::new(e))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::other("driver pipes are missing"));
                }
            }
        };
        Stats::bump(&stats.starts);
        let inbox = Arc::new(Inbox {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            event_cap: limits.inbox_events,
            hard_cap: limits.inbox_hard,
        });
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(limits.out_queue);
        std::thread::Builder::new()
            .name("saw-driver-writer".into())
            .spawn(move || writer_thread(stdin, rx))?;
        {
            let (inbox, stats, limits, log) = (
                Arc::clone(&inbox),
                Arc::clone(&stats),
                limits.clone(),
                Arc::clone(&log),
            );
            std::thread::Builder::new()
                .name("saw-driver-reader".into())
                .spawn(move || reader_thread(stdout, inbox, stats, limits, log))?;
        }
        {
            let (stats, limits, log) = (Arc::clone(&stats), limits.clone(), Arc::clone(&log));
            std::thread::Builder::new()
                .name("saw-driver-stderr".into())
                .spawn(move || stderr_thread(stderr, log, stats, limits))?;
        }
        Ok(Self {
            child,
            to_driver: Some(tx),
            inbox,
            stats,
            log,
            next_id: 1,
        })
    }

    /// The process id.
    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    /// The driver's stderr and log lines.
    pub fn log(&self) -> &Arc<LogRing> {
        &self.log
    }

    fn queue(&self, frame: &HostFrame) -> Result<(), CallError> {
        let bytes = encode_frame(frame).map_err(|e| CallError::Fault(e.to_string()))?;
        let tx = self.to_driver.as_ref().ok_or(CallError::Exited)?;
        match tx.try_send(bytes) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(CallError::QueueFull),
            Err(TrySendError::Disconnected(_)) => Err(CallError::Exited),
        }
    }

    /// Queues a request and returns its id.
    pub fn send_request(&mut self, body: Request, deadline: Duration) -> Result<u64, CallError> {
        let id = self.next_id;
        self.next_id += 1;
        self.queue(&HostFrame::Request {
            id,
            deadline_ms: u32::try_from(deadline.as_millis()).unwrap_or(u32::MAX),
            body,
        })?;
        Ok(id)
    }

    /// Queues link bytes. A full queue drops them and counts it.
    pub fn send_link_data(&self, link: &str, data: &[u8]) {
        let frame = HostFrame::LinkData {
            link: link.to_owned(),
            data: Bytes(data.to_vec()),
        };
        if self.queue(&frame).is_err() {
            Stats::bump(&self.stats.dropped_link_data);
        }
    }

    /// Queues the answer to a link call.
    pub fn send_link_result(&self, call: u64, result: LinkResult) -> Result<(), CallError> {
        self.queue(&HostFrame::LinkResult { call, result })
    }

    pub(crate) fn recv(&self, wait: Duration) -> Option<Inbound> {
        self.inbox.pop(wait)
    }

    /// Whether the process has exited (and reaps it if so).
    pub fn exited(&mut self) -> bool {
        self.child.exited()
    }

    /// Kills the process and reaps it. Idempotent.
    pub fn kill(&mut self) {
        self.to_driver = None;
        self.child.kill();
    }
}

impl Drop for DriverProcess {
    fn drop(&mut self) {
        self.kill();
    }
}
