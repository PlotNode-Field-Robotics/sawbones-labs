//! `saw-bench daemon`: the one long-lived process that holds the bench.
//!
//! **This is the trust boundary of the bench MCP.** The daemon is the only
//! process that opens an instrument or the state directory. It opens every
//! configured port once, at start ([`Daemon::start`] ticks the host once
//! before it listens), and no tool call opens one: calls are served by
//! [`crate::tools::Bench::call_tool_as`], which never ticks. It listens on a
//! Unix stream socket and serves the existing MCP protocol on each accepted
//! connection. Who is asking is decided here, from the socket and nowhere
//! else.
//!
//! ## Who is asking
//!
//! The daemon takes the peer's user id from the kernel (`SO_PEERCRED`,
//! [`crate::peer::peer_uid`]) and looks it up in the principal map from the
//! configuration file. A user id that maps to nothing is sent one fixed
//! host-written line and disconnected before a byte of its input is read.
//! Nothing a client sends can name, change or influence the principal: the
//! connection's principal is fixed when it is accepted and handed to the
//! bench with each call by the daemon's own code.
//!
//! Unix only. Linux only: `SO_PEERCRED` is read through `rustix`.
//!
//! ## One thread owns the bench
//!
//! The host, the readings, the cross-check pairs, the outbox writer and
//! every principal's latch live on one thread (the *bench thread*). A
//! connection thread reads and frames lines ([`crate::frame`]), runs the
//! MCP server for its connection, and for a tool call sends the principal
//! and the call to the bench thread and waits. So two connections see the
//! same readings, an instrument is polled only by the host's own schedule,
//! and the outbox has one writer, with no lock to get wrong. The bench
//! thread ticks the host when an instrument is due and not on any caller's
//! account.
//!
//! ## One latch per principal
//!
//! [`crate::latch::PrincipalLatches`], on the bench thread. A taint returned
//! to any connection of a principal is on that principal's latch for all its
//! connections, now and later, and on nobody else's. Handles (`rd-N`) stay
//! per connection, as the single-process mode had them.
//!
//! ## Bounds
//!
//! - Lines: 64 KiB ([`crate::frame::MAX_LINE`]), refused whole when longer;
//!   one 8 KiB read buffer per connection; a half-received line that waits
//!   30 s closes the connection.
//! - Replies: the envelope's own caps (host text 8 KiB, outside text 4 KiB).
//!   A reader that stops reading is cut off after 10 s of a blocked write.
//! - Connections: [`DaemonConfig::max_connections`] in all and
//!   [`DaemonConfig::max_per_principal`] for each principal, each one thread
//!   with a 512 KiB stack. An unmapped user or a connection over a limit
//!   costs the accept loop one short write.
//! - Pace: one message per 10 ms per connection.
//! - Handles: at most 256 per connection (the store's own cap), each a copy
//!   of one instrument's kept readings, so the most one connection can hold
//!   is 256 times the readings kept per instrument; `history` in the
//!   configuration (default 64) is the lever.
//! - A call waits at most 60 s for the bench thread.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use sawbones_mcp::store::Store;
use sawbones_mcp::{too_long_reply, Backend, Server};

use sawbones_instrument::{Clock, SystemClock};

use crate::config::Config;
use crate::daemon_config::{gid_in_group_file, DaemonConfig, GroupSpec, Principal};
use crate::frame::{Event, LineReader, Pacer, MIN_MESSAGE_GAP, PARTIAL_LINE_LIMIT};
use crate::host::Host;
use crate::latch::{read_record, PrincipalLatches};
use crate::outbox::{OutboxSink, StatedClock};
use crate::peer::{check_dir_chain, current_uid, peer_uid, PathProblem};
use crate::readers::real_opener_in;
use crate::tools::{self, Bench, Snapshot, INSTRUCTIONS, SERVER_NAME};

/// How long a blocked read waits before the connection looks at its flags.
const READ_POLL: Duration = Duration::from_secs(1);
/// How long a write may stay blocked before the reader is cut off.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a call waits for the bench thread.
const CALL_BOUND: Duration = Duration::from_secs(60);
/// The longest the bench thread sleeps between looks at the host.
const MAX_WAIT: Duration = Duration::from_millis(1000);
/// A connection thread's stack.
const STACK: usize = 512 * 1024;
/// The largest `/etc/group` read.
const GROUP_FILE_MAX: u64 = 1024 * 1024;

/// What an unmapped user is told. A fixed JSON-RPC error line.
pub const REFUSED_UNMAPPED: &str = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"refused: the user running this connection is not a principal of this bench"}}"#;
/// What a connection over a limit is told.
pub const REFUSED_BUSY: &str = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32003,"message":"refused: too many connections for this principal, or for the bench"}}"#;
const BENCH_GONE: &str = "the bench host is not running; this connection is closing";
const BENCH_SLOW: &str = "the bench host did not answer in time";

/// Why the daemon would not start or stopped. Host-written; no path text and
/// nothing from a peer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DaemonError {
    /// Not Linux.
    #[error("the daemon runs on Linux only")]
    Platform,
    /// The directory above the socket or the state directory failed a check.
    #[error("the {what} directory failed its check: {why}")]
    Directory {
        /// Which one.
        what: &'static str,
        /// The reason.
        why: PathProblem,
    },
    /// The socket could not be made as configured.
    #[error("the socket could not be set up: {0}")]
    Socket(&'static str),
    /// The socket could not be given to its group; says which of the two
    /// causes it was, and the operating system's error number.
    #[error("the socket could not be set up: {0} (error {1})")]
    SocketGroup(&'static str, i32),
    /// The host could not be built.
    #[error("the host could not be started: {0}")]
    Host(String),
    /// The bench thread ended.
    #[error("the bench thread ended; the daemon is stopping")]
    BenchEnded,
    /// An operating-system error.
    #[error("an operating-system error: {0}")]
    Io(String),
}

fn io_err(e: &io::Error) -> DaemonError {
    DaemonError::Io(e.kind().to_string())
}

/// The time limits of the daemon's connections. The defaults are what
/// production runs with; tests shorten them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuning {
    /// How long a blocked read waits before the connection looks at its flags.
    pub read_poll: Duration,
    /// How long a write may stay blocked before the reader is cut off.
    pub write_timeout: Duration,
    /// How long a line may stay half-received.
    pub partial_line_limit: Duration,
    /// The least time between two messages of one connection.
    pub min_gap: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            read_poll: READ_POLL,
            write_timeout: WRITE_TIMEOUT,
            partial_line_limit: PARTIAL_LINE_LIMIT,
            min_gap: MIN_MESSAGE_GAP,
        }
    }
}

/// What the daemon is started with.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The daemon's part of the configuration.
    pub config: DaemonConfig,
    /// The state directory: the outbox, the captures and the latch record.
    pub state_dir: PathBuf,
    /// The connection time limits.
    pub tuning: Tuning,
}

enum Req {
    Call {
        conn: u64,
        principal: Principal,
        name: String,
        arguments: Value,
        reply: SyncSender<(String, bool)>,
    },
    Close {
        conn: u64,
    },
    Stop,
}

struct Counts {
    total: usize,
    by_principal: BTreeMap<Principal, usize>,
}

struct Inner {
    map_config: DaemonConfig,
    tuning: Tuning,
    tx: SyncSender<Req>,
    stop: AtomicBool,
    bench_ended: AtomicBool,
    next_conn: AtomicU64,
    counts: Mutex<Counts>,
    socket: PathBuf,
}

/// A running daemon, listening.
pub struct Daemon {
    listener: UnixListener,
    inner: Arc<Inner>,
    bench: Option<JoinHandle<()>>,
}

impl fmt::Debug for Daemon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Daemon")
            .field("socket", &self.inner.socket)
            .finish_non_exhaustive()
    }
}

/// A handle that can stop a daemon from another thread (tests and the
/// binary's own shutdown path).
#[derive(Clone)]
pub struct Stopper {
    inner: Arc<Inner>,
}

impl Stopper {
    /// Asks the daemon to stop: the bench thread ends, connections close
    /// within a second and [`Daemon::serve`] returns.
    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        let _ = self.inner.tx.try_send(Req::Stop);
        // Wake the accept loop.
        let _ = UnixStream::connect(&self.inner.socket);
    }
}

impl Daemon {
    /// Builds the host on the bench thread with `make_host`, opens every
    /// port once (one tick), then makes the socket and listens.
    ///
    /// Nothing is listening until the ports have been opened, so no caller
    /// can be served before the bench is up, and nothing that connects
    /// causes an open.
    ///
    /// # Errors
    ///
    /// [`DaemonError`] when a directory fails its check, the socket cannot
    /// be made exactly as configured, or the host cannot be built.
    pub fn start<F>(settings: Settings, make_host: F) -> Result<Daemon, DaemonError>
    where
        F: FnOnce() -> Result<Host, String> + Send + 'static,
    {
        if !cfg!(target_os = "linux") {
            return Err(DaemonError::Platform);
        }
        let me = current_uid();
        check_dir_chain(&settings.state_dir, me)
            .map_err(|why| DaemonError::Directory { what: "state", why })?;
        let parent = settings
            .config
            .socket
            .parent()
            .ok_or(DaemonError::Socket("the socket path has no directory"))?;
        check_dir_chain(parent, me).map_err(|why| DaemonError::Directory {
            what: "socket",
            why,
        })?;

        let (tx, rx) = mpsc::sync_channel::<Req>(64);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let names: Vec<String> = settings
            .config
            .principals
            .principals()
            .map(|p| p.as_str().to_owned())
            .collect();
        let state_dir = settings.state_dir.clone();
        let bench = std::thread::Builder::new()
            .name("bench".to_owned())
            .spawn(move || bench_thread(make_host, &names, &state_dir, me, &rx, &ready_tx))
            .map_err(|e| io_err(&e))?;
        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(m)) => {
                let _ = bench.join();
                return Err(DaemonError::Host(m));
            }
            Err(_) => return Err(DaemonError::BenchEnded),
        }

        let listener = match bind_socket(&settings.config, me) {
            Ok(l) => l,
            Err(e) => {
                let _ = tx.send(Req::Stop);
                let _ = bench.join();
                return Err(e);
            }
        };
        let socket = settings.config.socket.clone();
        let inner = Arc::new(Inner {
            map_config: settings.config,
            tuning: settings.tuning,
            tx,
            stop: AtomicBool::new(false),
            bench_ended: AtomicBool::new(false),
            next_conn: AtomicU64::new(1),
            counts: Mutex::new(Counts {
                total: 0,
                by_principal: BTreeMap::new(),
            }),
            socket,
        });
        Ok(Daemon {
            listener,
            inner,
            bench: Some(bench),
        })
    }

    /// A handle that stops this daemon.
    #[must_use]
    pub fn stopper(&self) -> Stopper {
        Stopper {
            inner: Arc::clone(&self.inner),
        }
    }

    /// Where it listens.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.inner.socket
    }

    /// Accepts connections until stopped, or until the bench thread ends
    /// (an error: the daemon must not keep a socket open with nothing
    /// behind it). Removes the socket file on the way out.
    ///
    /// # Errors
    ///
    /// [`DaemonError::BenchEnded`] when the bench thread stopped by itself.
    pub fn serve(mut self) -> Result<(), DaemonError> {
        let watcher = {
            let inner = Arc::clone(&self.inner);
            let handle = self.bench.take();
            std::thread::Builder::new()
                .name("bench-watch".to_owned())
                .spawn(move || {
                    if let Some(h) = handle {
                        let _ = h.join();
                    }
                    if !inner.stop.load(Ordering::SeqCst) {
                        inner.bench_ended.store(true, Ordering::SeqCst);
                        inner.stop.store(true, Ordering::SeqCst);
                        let _ = UnixStream::connect(&inner.socket);
                    }
                })
                .map_err(|e| io_err(&e))?
        };
        for incoming in self.listener.incoming() {
            if self.inner.stop.load(Ordering::SeqCst) {
                break;
            }
            match incoming {
                Ok(stream) => accept(&self.inner, stream),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        remove_own_socket(&self.inner.socket);
        let _ = self.inner.tx.try_send(Req::Stop);
        let ended = self.inner.bench_ended.load(Ordering::SeqCst);
        let _ = watcher.join();
        if ended {
            Err(DaemonError::BenchEnded)
        } else {
            Ok(())
        }
    }
}

/// The host the daemon runs: the real readers, on the system clock, with the
/// export outbox in `state_dir`. Built on the bench thread (the host is not
/// `Send`), so it is a function to call there.
///
/// # Errors
///
/// Never, today; the type leaves room for a reader that cannot be built.
pub fn real_host(config: Config, state_dir: &Path) -> Result<Host, String> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let stated = StatedClock::new(Arc::clone(&clock), config.time_source);
    let heartbeat = Duration::from_secs(config.heartbeat_s);
    let dir = state_dir.to_path_buf();
    let opener_clock = Arc::clone(&clock);
    let mut host = Host::new(config, clock, move |c| {
        real_opener_in(c, Arc::clone(&opener_clock), Some(dir.clone()))
    });
    // If the outbox cannot open, the bench still serves readings and
    // bench_status says the outbox is off.
    match OutboxSink::open(state_dir, stated, heartbeat) {
        Ok(sink) => host.set_sink(Box::new(sink)),
        Err(e) => eprintln!("saw-bench: {e}; serving without the outbox"),
    }
    Ok(host)
}

#[cfg(target_os = "linux")]
fn has_effective_group(g: u32) -> bool {
    rustix::process::getegid().as_raw() == g
}
#[cfg(not(target_os = "linux"))]
fn has_effective_group(_g: u32) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn in_group(g: u32) -> bool {
    has_effective_group(g)
        || rustix::process::getgroups()
            .map(|v| v.iter().any(|x| x.as_raw() == g))
            .unwrap_or(false)
}
#[cfg(not(target_os = "linux"))]
fn in_group(_g: u32) -> bool {
    false
}

fn remove_own_socket(path: &Path) {
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if m.file_type().is_socket() && m.uid() == current_uid() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Makes the listening socket exactly as configured, or refuses.
///
/// The directory above it has been checked. The socket is made under a
/// umask that leaves it owner-only, then given its group and its mode, then
/// looked at again: only the configured group and mode are ever reachable,
/// and nothing is reachable in between.
fn bind_socket(config: &DaemonConfig, me: u32) -> Result<UnixListener, DaemonError> {
    let path = &config.socket;
    match std::fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.file_type().is_socket() {
                return Err(DaemonError::Socket(
                    "the socket path exists and is not a socket",
                ));
            }
            if m.uid() != me {
                return Err(DaemonError::Socket(
                    "an old socket there is not this user's",
                ));
            }
            match UnixStream::connect(path) {
                Ok(_) => {
                    return Err(DaemonError::Socket(
                        "another daemon is already listening there",
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path).map_err(|e| io_err(&e))?;
                }
                Err(_) => {
                    return Err(DaemonError::Socket(
                        "an old socket there could not be tested",
                    ))
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => {
            return Err(DaemonError::Socket(
                "the socket path could not be looked at",
            ))
        }
    }
    let gid = match &config.socket_group {
        None => None,
        Some(GroupSpec::Gid(g)) => Some(*g),
        Some(GroupSpec::Name(n)) => Some(group_id(n)?),
    };
    #[cfg(target_os = "linux")]
    {
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    }
    let listener = UnixListener::bind(path).map_err(|e| io_err(&e))?;
    let finish = || -> Result<(), DaemonError> {
        if let Some(g) = gid {
            // A socket made by this process already has its effective group;
            // nothing needs to be given away (the unit sets Group= to the
            // socket's group, so no chown call, which its system-call filter
            // refuses, is made). Otherwise a process may give a file it owns
            // to a group it is a member of, with no capability.
            if !has_effective_group(g) {
                std::os::unix::fs::lchown(path, None, Some(g)).map_err(|e| {
                    let code = e.raw_os_error().unwrap_or(0);
                    if in_group(g) {
                        DaemonError::SocketGroup(
                            "the daemon is in the socket's group but the system refused to hand the socket over (a system-call filter or sandbox on chown?)",
                            code,
                        )
                    } else {
                        DaemonError::SocketGroup(
                            "the daemon's user is not in the socket's group (list it in the unit's SupplementaryGroups= or make it the unit's Group=)",
                            code,
                        )
                    }
                })?;
            }
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(config.socket_mode))
            .map_err(|e| io_err(&e))?;
        let m = std::fs::symlink_metadata(path).map_err(|e| io_err(&e))?;
        let right_group = gid.is_none_or(|g| m.gid() == g);
        if !m.file_type().is_socket()
            || m.uid() != me
            || !right_group
            || m.mode() & 0o7777 != config.socket_mode
        {
            return Err(DaemonError::Socket(
                "the socket's owner, group or mode is not what was configured",
            ));
        }
        Ok(())
    };
    if let Err(e) = finish() {
        remove_own_socket(path);
        return Err(e);
    }
    Ok(listener)
}

fn group_id(name: &str) -> Result<u32, DaemonError> {
    use std::io::Read;
    let f = std::fs::File::open("/etc/group").map_err(|e| io_err(&e))?;
    let mut text = String::new();
    f.take(GROUP_FILE_MAX)
        .read_to_string(&mut text)
        .map_err(|e| io_err(&e))?;
    gid_in_group_file(&text, name).ok_or(DaemonError::Socket("the socket's group does not exist"))
}

/// The bench thread: builds the host, opens every port once, then serves
/// calls and ticks the host when an instrument is due.
fn bench_thread<F>(
    make_host: F,
    principals: &[String],
    state_dir: &Path,
    me: u32,
    rx: &Receiver<Req>,
    ready: &SyncSender<Result<(), String>>,
) where
    F: FnOnce() -> Result<Host, String>,
{
    let mut host = match make_host() {
        Ok(h) => h,
        Err(m) => {
            let _ = ready.send(Err(m));
            return;
        }
    };
    // The one open of every configured port.
    host.tick();
    let mut bench = Bench::served(host);
    let mut latches = PrincipalLatches::new(
        principals.iter().map(String::as_str),
        read_record(state_dir, me),
        Some(state_dir.to_path_buf()),
    );
    if ready.send(Ok(())).is_err() {
        return;
    }
    let mut stores: BTreeMap<u64, Store<Snapshot>> = BTreeMap::new();
    loop {
        match rx.recv_timeout(wait(bench.host())) {
            Ok(Req::Call {
                conn,
                principal,
                name,
                arguments,
                reply,
            }) => {
                let out = match latches.get_mut(principal.as_str()) {
                    Some(latch) => {
                        let store = stores.entry(conn).or_default();
                        let out =
                            bench.call_tool_as(principal.as_str(), latch, store, &name, arguments);
                        latches.after_call(principal.as_str());
                        out
                    }
                    None => ("no latch for this principal".to_owned(), true),
                };
                let _ = reply.send(out);
            }
            Ok(Req::Close { conn }) => {
                stores.remove(&conn);
            }
            Ok(Req::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if let Some(due) = bench.host().next_due() {
            if due.nanos_since(bench.host().now()) <= 0 {
                bench.host_mut().tick();
            }
        }
    }
}

/// How long until the next instrument is due, at most [`MAX_WAIT`].
fn wait(host: &Host) -> Duration {
    let Some(due) = host.next_due() else {
        return MAX_WAIT;
    };
    let ns = due.nanos_since(host.now()).max(0);
    Duration::from_nanos(u64::try_from(ns).unwrap_or(0)).min(MAX_WAIT)
}

/// Decides one accepted connection: who it is, whether there is room, and
/// then a thread for it.
fn accept(inner: &Arc<Inner>, stream: UnixStream) {
    if inner.stop.load(Ordering::SeqCst) {
        return;
    }
    let uid = match peer_uid(&stream) {
        Ok(u) => u,
        Err(_) => return,
    };
    let Some(principal) = inner.map_config.principals.of_uid(uid).cloned() else {
        refuse(stream, REFUSED_UNMAPPED);
        return;
    };
    let admitted = {
        let Ok(mut c) = inner.counts.lock() else {
            return;
        };
        let mine = c.by_principal.get(&principal).copied().unwrap_or(0);
        if c.total >= inner.map_config.max_connections || mine >= inner.map_config.max_per_principal
        {
            false
        } else {
            c.total += 1;
            *c.by_principal.entry(principal.clone()).or_insert(0) += 1;
            true
        }
    };
    if !admitted {
        refuse(stream, REFUSED_BUSY);
        return;
    }
    let conn = inner.next_conn.fetch_add(1, Ordering::SeqCst);
    let guard = ConnGuard {
        inner: Arc::clone(inner),
        principal: principal.clone(),
        conn,
    };
    let for_thread = Arc::clone(inner);
    let spawned = std::thread::Builder::new()
        .name(format!("conn-{conn}"))
        .stack_size(STACK)
        .spawn(move || {
            let _guard = guard;
            connection(&for_thread, stream, &principal, conn);
        });
    if spawned.is_err() {
        // The closure (and its guard) dropped with the failed spawn.
    }
}

/// Counts a connection while it lives and tells the bench thread when it
/// ends.
struct ConnGuard {
    inner: Arc<Inner>,
    principal: Principal,
    conn: u64,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let _ = self.inner.tx.try_send(Req::Close { conn: self.conn });
        if let Ok(mut c) = self.inner.counts.lock() {
            c.total = c.total.saturating_sub(1);
            if let Some(n) = c.by_principal.get_mut(&self.principal) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    c.by_principal.remove(&self.principal);
                }
            }
        }
    }
}

fn refuse(mut stream: UnixStream, line: &str) {
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.write_all(b"\n");
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

/// The MCP backend of one connection: constants for the lists, the bench
/// thread for the calls. It holds the principal the daemon decided on.
struct ConnBackend {
    tx: SyncSender<Req>,
    conn: u64,
    principal: Principal,
}

impl Backend for ConnBackend {
    fn server_name(&self) -> &'static str {
        SERVER_NAME
    }

    fn instructions(&self) -> &'static str {
        INSTRUCTIONS
    }

    fn tools_list(&self) -> Value {
        tools::list()
    }

    fn has_tool(&self, name: &str) -> bool {
        tools::find(name).is_some()
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (String, bool) {
        let (reply, answer) = mpsc::sync_channel(1);
        let req = Req::Call {
            conn: self.conn,
            principal: self.principal.clone(),
            name: name.to_owned(),
            arguments,
            reply,
        };
        if self.tx.send(req).is_err() {
            return (BENCH_GONE.to_owned(), true);
        }
        match answer.recv_timeout(CALL_BOUND) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => (BENCH_SLOW.to_owned(), true),
            Err(RecvTimeoutError::Disconnected) => (BENCH_GONE.to_owned(), true),
        }
    }
}

/// Serves one connection until it closes, misbehaves or the daemon stops.
fn connection(inner: &Inner, stream: UnixStream, principal: &Principal, conn: u64) {
    let tuning = inner.tuning;
    if stream.set_read_timeout(Some(tuning.read_poll)).is_err()
        || stream
            .set_write_timeout(Some(tuning.write_timeout))
            .is_err()
    {
        return;
    }
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut out = stream;
    let mut reader = LineReader::new(read_half);
    let mut server = Server::with_backend(ConnBackend {
        tx: inner.tx.clone(),
        conn,
        principal: principal.clone(),
    });
    let mut pacer = Pacer::new(tuning.min_gap);
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let event = match reader.read_event() {
            Ok(e) => e,
            Err(_) => return,
        };
        let reply = match event {
            Event::Eof => return,
            Event::Idle => {
                if reader
                    .partial_for()
                    .is_some_and(|t| t > tuning.partial_line_limit)
                {
                    return;
                }
                continue;
            }
            Event::TooLong => {
                std::thread::sleep(pacer.delay());
                Some(too_long_reply())
            }
            Event::Line(line) => {
                std::thread::sleep(pacer.delay());
                server.handle(&line)
            }
        };
        if let Some(reply) = reply {
            if out
                .write_all(reply.as_bytes())
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush())
                .is_err()
            {
                return;
            }
        }
    }
}
