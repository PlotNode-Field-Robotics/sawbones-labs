//! The daemon, the front end and the principal, against a real socket.
//!
//! Most tests start the daemon in this process (the same code `saw-bench
//! daemon` runs) on a socket in a private directory, and drive it through
//! real `saw-bench front` processes or through raw connections. The tests
//! that need two different user ids run only as root, where they can drop to
//! unprivileged ids with `setpriv`; the unprivileged test jobs skip them and
//! say so, and the `root-only daemon tests` step of the bench MVP workflow
//! runs exactly those under `sudo` and fails if any is skipped. Every id,
//! name and value here is synthetic.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use sawbones_mvp_host::daemon::{
    real_host, Daemon, DaemonError, Settings, Stopper, Tuning, REFUSED_BUSY, REFUSED_UNMAPPED,
};
use sawbones_mvp_host::daemon_config;
use sawbones_mvp_host::peer::{current_uid, PathProblem};
use sawbones_mvp_host::sim::build_tree;

static NEXT: AtomicU64 = AtomicU64::new(0);
const BOUND: Duration = Duration::from_secs(20);
/// A group the unprivileged test users share with the socket (`nogroup`).
const SHARED_GID: u32 = 65534;

fn is_root() -> bool {
    current_uid() == 0
}

/// Where the tests make their directories: the target directory's tmp, or,
/// when that sits somewhere the daemon refuses (under `/tmp`, say), the
/// workspace's own `target/`, so the tests run anywhere.
///
/// `SAW_DAEMON_TEST_DIR` names a directory to use instead; if the daemon's
/// directory check refuses it the test panics, naming it and the reason. The
/// root-only step of CI sets it: a root daemon refuses directories owned by the runner user,
/// which is where the build's own `tmp` is.
fn scratch_base() -> PathBuf {
    let me = current_uid();
    if let Some(given) = std::env::var_os("SAW_DAEMON_TEST_DIR").map(PathBuf::from) {
        // Asked for by name: use it or say why not, never fall back silently.
        std::fs::create_dir_all(&given).unwrap_or_else(|e| {
            panic!(
                "SAW_DAEMON_TEST_DIR {} cannot be created: {e}",
                given.display()
            )
        });
        let real = std::fs::canonicalize(&given)
            .unwrap_or_else(|e| panic!("SAW_DAEMON_TEST_DIR {}: {e}", given.display()));
        if let Err(problem) = sawbones_mvp_host::peer::check_dir_chain(&real, me) {
            panic!(
                "SAW_DAEMON_TEST_DIR {} is refused by the daemon's directory check: {problem:?} (the directory and every parent must be owned by uid {me} or root and not writable by group or others)",
                real.display()
            );
        }
        return real;
    }
    for base in [
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/daemon-tests"),
    ] {
        std::fs::create_dir_all(&base).unwrap();
        let Ok(real) = std::fs::canonicalize(&base) else {
            continue;
        };
        if sawbones_mvp_host::peer::check_dir_chain(&real, me).is_ok() {
            return real;
        }
    }
    panic!("no directory the daemon accepts for the tests: put the workspace under a directory only you or root can write");
}

/// A private directory whose every parent passes the daemon's own check.
fn new_dir(tag: &str) -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let base = scratch_base();
    // Short: the socket path inside it must fit a Unix address (107 bytes)
    // under a CI workspace path, so the test's name goes in a file.
    let dir = base.join(format!("d{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("test-name"), tag).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// The binary under test: `SAW_BENCH_BIN` when set (a copy in a directory the
/// test's unprivileged users can reach, as in the root-only CI step), else
/// the one cargo built.
fn saw_bench() -> &'static str {
    static BIN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        std::env::var("SAW_BENCH_BIN")
            .unwrap_or_else(|_| env!("CARGO_BIN_EXE_saw-bench").to_owned())
    })
}

struct World {
    dir: PathBuf,
    sock_dir: PathBuf,
    state: PathBuf,
    sys: PathBuf,
}

impl World {
    fn new(tag: &str) -> World {
        let dir = new_dir(tag);
        let sock_dir = dir.join("run");
        let state = dir.join("state");
        let sys = dir.join("tree");
        for d in [&sock_dir, &state, &sys] {
            std::fs::create_dir(d).unwrap();
        }
        std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o711)).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        build_tree(&sys).unwrap();
        World {
            dir,
            sock_dir,
            state,
            sys,
        }
    }

    fn socket(&self) -> PathBuf {
        self.sock_dir.join("saw-bench.sock")
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("saw-bench.toml")
    }

    fn config_text(&self, daemon_extra: &str, principals: &[(&str, u32)]) -> String {
        let r = self.sys.display();
        let mut t = format!(
            r#"[host]
poll_ms = 200
history = 16
bench_max_volts = "12"
usb_sys_root = "{r}/sys"
time_source = "real_time_clock"
heartbeat_s = 2

[[instrument]]
id = "usbpower"
kind = "km003c"
discover = "{r}/sys/class/hwmon"

[[instrument]]
id = "climate"
kind = "sht45"
discover = "{r}/sys/class/hwmon"

[[instrument]]
id = "probe"
kind = "ds18b20"
sysfs = "{r}/sys/bus/w1/devices/28-00000000abcd"

[[instrument]]
id = "brain"
kind = "brain"
sys_root = "{r}/sys"
proc_root = "{r}/proc"

[[pair]]
name = "bench_temp"
a = "climate/temp"
b = "probe/probe"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000

[daemon]
socket = "{sock}"
{daemon_extra}
"#,
            sock = self.socket().display()
        );
        for (name, uid) in principals {
            t.push_str(&format!(
                "\n[[principal]]\nname = \"{name}\"\nuid = {uid}\n"
            ));
        }
        t
    }
}

impl std::fmt::Debug for Running {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Running")
    }
}

struct Running {
    stopper: Stopper,
    join: Option<JoinHandle<Result<(), DaemonError>>>,
}

impl Running {
    fn stop(mut self) {
        self.stopper.stop();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stopper.stop();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Gives a child the chance to exit on its own (stdin closed, then up to
/// `grace` of polling) before it is killed: SIGKILL while an instrumented
/// child writes its .profraw at exit truncates the file (#383).
fn stop_child(child: &mut Child, grace: Duration) {
    drop(child.stdin.take());
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn try_start(world: &World, text: &str, tuning: Tuning) -> Result<Running, DaemonError> {
    try_start_as(world, text, tuning, true)
}

fn try_start_as(
    world: &World,
    text: &str,
    tuning: Tuning,
    allow_own_uid: bool,
) -> Result<Running, DaemonError> {
    try_start_signed(world, text, tuning, allow_own_uid, None, None)
}

/// [`try_start_as`] with the start arguments that bind the signature: the
/// allowed-signers file and the bench id (#496, #497).
fn try_start_signed(
    world: &World,
    text: &str,
    tuning: Tuning,
    allow_own_uid: bool,
    allowed_signers: Option<PathBuf>,
    bench_id: Option<&str>,
) -> Result<Running, DaemonError> {
    std::fs::write(world.config_path(), text).unwrap();
    let (config, daemon) = daemon_config::load(&world.config_path()).expect("configuration");
    let state = world.state.clone();
    let daemon = Daemon::start(
        Settings {
            config: daemon,
            state_dir: world.state.clone(),
            tuning,
            config_path: Some(world.config_path()),
            allowed_signers,
            bench_id: bench_id.map(str::to_owned),
            allow_own_uid,
        },
        move || real_host(config, &state),
    )?;
    let stopper = daemon.stopper();
    let join = std::thread::spawn(move || daemon.serve());
    Ok(Running {
        stopper,
        join: Some(join),
    })
}

fn fast() -> Tuning {
    Tuning {
        read_poll: Duration::from_millis(100),
        write_timeout: Duration::from_millis(800),
        partial_line_limit: Duration::from_millis(1500),
        min_gap: Duration::from_millis(1),
        state_sweep: Duration::from_millis(300),
    }
}

fn start(world: &World, principals: &[(&str, u32)]) -> Running {
    try_start(world, &world.config_text("", principals), fast()).expect("daemon starts")
}

/// An MCP client over a real `saw-bench front` process.
struct Front {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<String>,
    next: i64,
}

impl Front {
    fn spawn(socket: &Path) -> Front {
        Front::spawn_cmd(Command::new(saw_bench()), socket)
    }

    /// As another user: `setpriv` drops to `uid` and the shared group.
    fn spawn_as(socket: &Path, uid: u32, gid: u32) -> Front {
        let mut c = Command::new("setpriv");
        c.args([
            "--reuid",
            &uid.to_string(),
            "--regid",
            &gid.to_string(),
            "--clear-groups",
            saw_bench(),
        ]);
        Front::spawn_cmd(c, socket)
    }

    fn spawn_cmd(mut cmd: Command, socket: &Path) -> Front {
        let mut child = cmd
            .args(["front", "--socket"])
            .arg(socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn front");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match r.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Front {
            child,
            stdin,
            rx,
            next: 1,
        }
    }

    fn send(&mut self, v: &Value) {
        let mut line = serde_json::to_string(v).unwrap();
        line.push('\n');
        let s = self.stdin.as_mut().unwrap();
        s.write_all(line.as_bytes()).unwrap();
        s.flush().unwrap();
    }

    fn recv(&mut self) -> Option<Value> {
        match self.rx.recv_timeout(BOUND) {
            Ok(l) => Some(serde_json::from_str(&l).expect("a JSON line")),
            Err(RecvTimeoutError::Timeout) => panic!("no reply within {BOUND:?}"),
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let r = self.recv().expect("a reply");
        assert_eq!(r["id"], id, "{r}");
        r
    }

    fn init(&mut self) -> Value {
        let r = self.request(
            "initialize",
            json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        r
    }

    fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let r = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let res = &r["result"];
        assert!(res.is_object(), "{r}");
        (
            res["content"][0]["text"].as_str().unwrap().to_owned(),
            res["isError"].as_bool().unwrap(),
        )
    }

    /// The whole `tools/call` result object.
    fn call_full(&mut self, tool: &str, arguments: Value) -> Value {
        let r = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        assert!(r["result"].is_object(), "{r}");
        r["result"].clone()
    }

    /// Closes stdin and waits for the process; returns (status, stderr).
    fn finish(mut self) -> (Option<i32>, String) {
        self.stdin = None;
        let deadline = Instant::now() + BOUND;
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                let mut err = String::new();
                if let Some(mut e) = self.child.stderr.take() {
                    let _ = e.read_to_string(&mut err);
                }
                return (st.code(), err);
            }
            assert!(Instant::now() < deadline, "the front end did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits for the process to exit by itself, with stdin still open.
    fn wait_exit(&mut self) -> (Option<i32>, String) {
        let deadline = Instant::now() + BOUND;
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                let mut err = String::new();
                if let Some(mut e) = self.child.stderr.take() {
                    let _ = e.read_to_string(&mut err);
                }
                return (st.code(), err);
            }
            assert!(Instant::now() < deadline, "the front end did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Front {
    fn drop(&mut self) {
        drop(self.stdin.take());
        stop_child(&mut self.child, Duration::from_secs(5));
    }
}

/// The latch line of a result, up to the first ';' after it.
fn latch_of(text: &str) -> String {
    let i = text.find("latch: tripped by").expect("a latch line");
    let rest = &text[i..];
    rest[..rest.find(';').unwrap_or(rest.len())].to_owned()
}

fn raw(socket: &Path) -> UnixStream {
    let s = UnixStream::connect(socket).expect("connect");
    s.set_read_timeout(Some(BOUND)).unwrap();
    s.set_write_timeout(Some(BOUND)).unwrap();
    s
}

fn raw_line(s: &mut UnixStream) -> Option<String> {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match s.read(&mut b) {
            Ok(0) => {
                return (!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned())
            }
            Ok(_) => {
                if b[0] == b'\n' {
                    return Some(String::from_utf8_lossy(&line).into_owned());
                }
                line.push(b[0]);
            }
            Err(_) => return None,
        }
    }
}

const PING: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n";

fn ping_works(socket: &Path) -> bool {
    let mut s = raw(socket);
    s.write_all(PING).unwrap();
    raw_line(&mut s).is_some_and(|l| l.contains("\"id\":7") && l.contains("result"))
}

fn skip_unless_root(name: &str) -> bool {
    if is_root() {
        return false;
    }
    eprintln!("SKIPPED {name}: needs root, to run front ends as two different users (the `root-only daemon tests` step of the bench MVP workflow runs it under sudo)");
    true
}

// ---- the eight tools through the daemon and a front end ---------------------

#[test]
fn the_pinned_list_and_initialize_come_through_the_front_end_unchanged() {
    let w = World::new("golden");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut f = Front::spawn(&w.socket());
    let init = f.init();
    let golden: Value = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/initialize.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        init["result"], golden,
        "initialize through the daemon is the pinned one"
    );
    let list = f.request("tools/list", json!({}));
    let golden: Value = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/tools_list.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        list["result"], golden,
        "tools/list through the daemon is the pinned one"
    );
}

#[test]
fn every_tool_answers_through_the_front_end_with_host_lines_before_the_latch_line() {
    let w = World::new("tools");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut f = Front::spawn(&w.socket());
    f.init();
    let mut status = String::new();
    for _ in 0..40 {
        let (s, err) = f.call("orient", json!({}));
        assert!(!err, "{s}");
        status = s;
        if status.contains("4 serving") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        status.starts_with("bench: saw-bench (live) at "),
        "{status}"
    );
    assert!(status.contains("4 instrument(s), 4 serving"), "{status}");
    assert!(status.contains("principal: mac-1 "), "{status}");
    assert!(
        status.contains(
            "\nlatch: mac-1 (you) tripped by host start; it sees text from this bench only"
        ),
        "{status}"
    );
    assert!(!status.contains(sawbones_reading::FENCE_OPEN), "{status}");
    for (tool, args) in [
        ("inventory", json!({})),
        ("inventory", json!({ "kind": "usb" })),
        ("describe", json!({ "item_id": "usb/1-1.3" })),
        ("crosscheck", json!({})),
        ("energy", json!({})),
        ("joints", json!({})),
        ("read", json!({ "instrument": "usbpower" })),
        ("session_query", json!({})),
    ] {
        let (text, err) = f.call(tool, args);
        assert!(!err, "{tool}: {text}");
        let latch = text
            .find("latch: tripped by")
            .unwrap_or_else(|| panic!("{tool}: {text}"));
        if let Some(fence) = text.find(sawbones_reading::FENCE_OPEN) {
            assert!(
                fence > latch,
                "{tool}: outside text comes after the latch line"
            );
        }
    }
    let (inv, _) = f.call("inventory", json!({}));
    // Each port is opened once, at start: the readers were opened one time.
    assert!(inv.matches("opened 1 time(s)").count() == 4, "{inv}");
}

#[test]
fn many_calls_from_two_connections_open_nothing_and_poll_on_the_hosts_schedule() {
    let w = World::new("nopoll");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut a = Front::spawn(&w.socket());
    let mut b = Front::spawn(&w.socket());
    a.init();
    b.init();
    std::thread::sleep(Duration::from_millis(600));
    let made = |s: &str| -> u64 {
        let i = s.find("reading(s) made").unwrap();
        s[..i]
            .rsplit([' ', '\n'])
            .find_map(|t| t.parse().ok())
            .unwrap()
    };
    // How many readings one poll makes: the host makes them in a burst at
    // each tick, so the largest rise between two close looks (20 ms apart,
    // for one second, several polls of 200 ms) is one tick's worth.
    let mut per_poll = 1u64;
    let mut prev = made(&a.call("orient", json!({})).0);
    let looks_until = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < looks_until {
        std::thread::sleep(Duration::from_millis(20));
        let now = made(&a.call("orient", json!({})).0);
        per_poll = per_poll.max(now - prev);
        prev = now;
    }
    assert!(per_poll > 1, "no tick seen in a second");
    let (s0, _) = a.call("orient", json!({}));
    let base0 = made(&s0);
    // A quiet baseline over two seconds with nobody asking anything. It is
    // reported if the test fails, but it is not what the test compares with:
    // a loaded runner can starve the idle bench thread, and a starved quiet
    // window would fail an honest daemon (it did, on GitHub: 70 quiet against
    // 140 busy, where the busy window ran at the nominal rate).
    std::thread::sleep(Duration::from_millis(2000));
    let (s1, _) = a.call("orient", json!({}));
    let quiet = made(&s1) - base0;
    // Two seconds with both connections calling as fast as they can.
    let start_made = made(&s1);
    let busy_from = Instant::now();
    let stop = busy_from + Duration::from_millis(2000);
    let mut calls = 0u32;
    while Instant::now() < stop {
        a.call("read", json!({ "instrument": "usbpower" }));
        b.call("read", json!({ "instrument": "climate" }));
        calls += 2;
    }
    let (s2, _) = b.call("orient", json!({}));
    let busy = made(&s2) - start_made;
    let elapsed_ms = u64::try_from(busy_from.elapsed().as_millis()).unwrap();
    assert!(calls > 20, "only {calls} calls");
    // The bound is by wall time, from the host's own schedule: it ticks every
    // `poll_ms` (200, in the file above) whatever the callers do, so a busy
    // window of `elapsed_ms` holds at most `elapsed_ms / poll_ms` ticks, plus
    // one for the phase of the first tick and one for the closing status,
    // and each tick makes `per_poll` readings (measured above). Calls cannot
    // loosen it, and load cannot trip it (a slow machine ticks less, never
    // more). A call that caused a poll would add a tick per call: with
    // hundreds of calls, `busy` would pass the bound by far.
    let poll_ms = 200u64;
    let allowed = (elapsed_ms / poll_ms + 2) * per_poll;
    assert!(
        busy <= allowed,
        "readings made: {busy} in {elapsed_ms} ms with {calls} calls, allowed {allowed} \
         (one poll is {per_poll}); a quiet two seconds made {quiet}"
    );
    let (inv, _) = b.call("inventory", json!({}));
    assert_eq!(inv.matches("opened 1 time(s)").count(), 4, "{inv}");
}

// ---- wait_for ---------------------------------------------------------------

#[test]
fn a_waiting_connection_does_not_block_the_bench_for_another() {
    let w = World::new("waitfor");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut a = Front::spawn(&w.socket());
    let mut b = Front::spawn(&w.socket());
    a.init();
    b.init();
    // `a` waits 6 s for a temperature that never comes, asking for progress.
    let waiter = std::thread::spawn(move || {
        let id = a.next;
        a.next += 1;
        a.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {
                "name": "wait_for",
                "arguments": { "any": [{ "source": "climate/temp", "cmp": "lt", "value": "-100" }], "timeout_s": 6 },
                "_meta": { "progressToken": "w-1" },
            },
        }));
        let began = Instant::now();
        let mut notes = Vec::new();
        loop {
            let m = a.recv().expect("a message");
            if m["id"] == id {
                return (a, notes, m, began.elapsed());
            }
            notes.push(m);
        }
    });
    std::thread::sleep(Duration::from_millis(300));
    // While it waits, another principal's connection is answered promptly,
    // many times: the bench thread is not held.
    let until = Instant::now() + Duration::from_millis(3000);
    let mut answered = 0;
    while Instant::now() < until {
        let began = Instant::now();
        let (t, err) = b.call("read", json!({ "instrument": "climate" }));
        assert!(!err, "{t}");
        assert!(
            began.elapsed() < Duration::from_millis(1500),
            "a read took {:?} while another connection waited",
            began.elapsed()
        );
        answered += 1;
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(answered > 5, "{answered}");
    let (_a, notes, reply, took) = waiter.join().unwrap();
    // The wait ran its time, and a timeout is a normal result with the state.
    assert!(took >= Duration::from_millis(5500), "{took:?}");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let t = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(t.starts_with("timed_out, waited 6000 ms of 6000 ms"), "{t}");
    assert_eq!(
        reply["result"]["structuredContent"]["saw"]["outcome"],
        "timed_out"
    );
    // At least one progress notification (one every 5 s), before the reply.
    assert!(!notes.is_empty(), "no progress in {took:?}");
    for n in &notes {
        assert_eq!(n["method"], "notifications/progress", "{n}");
        assert_eq!(n["params"]["progressToken"], "w-1");
        assert_eq!(n["params"]["total"], 6000);
    }
    // The daemon polled on its own schedule throughout: nothing was opened
    // by the wait.
    let (inv, _) = b.call("inventory", json!({}));
    assert_eq!(inv.matches("opened 1 time(s)").count(), 4, "{inv}");
}

#[test]
fn review_416_a_replaced_connection_ends_its_wait_at_once() {
    // A connection replaced while it waits must end its wait at once, not
    // poll the bench for up to 110 s holding a thread and a place.
    let w = World::new("r416-evict");
    let me = current_uid();
    std::fs::write(
        w.config_path(),
        w.config_text(
            "max_connections = 2\nmax_connections_per_principal = 1",
            &[("mac-1", me)],
        ),
    )
    .unwrap();
    let mut daemon = spawn_daemon(&w);
    wait_socket(&w);
    let pid = daemon.id();
    std::thread::sleep(Duration::from_millis(700));
    let threads0 = proc_count(pid, "threads");
    let mut a = raw(&w.socket());
    a.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"0\"}}}\n")
        .unwrap();
    assert!(raw_line(&mut a).unwrap().contains("\"id\":1"));
    a.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .unwrap();
    a.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"wait_for\",\"arguments\":{\"any\":[{\"source\":\"climate/temp\",\"cmp\":\"lt\",\"value\":\"-100\"}],\"timeout_s\":110}}}\n")
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        proc_count(pid, "threads") > threads0,
        "the waiting connection has a thread"
    );
    // The principal's limit is one: a new connection replaces the waiting one.
    let mut b = raw(&w.socket());
    b.write_all(PING).unwrap();
    assert!(raw_line(&mut b).unwrap().contains("\"id\":7"));
    // The replaced connection's thread ends within a few seconds, not 110.
    wait_until("the replaced wait's thread ends", || {
        proc_count(pid, "threads") <= threads0 + 1
    });
    drop(b);
    let _ = daemon.kill();
    let _ = daemon.wait();
}

// ---- who is asking ----------------------------------------------------------

#[test]
fn nothing_a_client_sends_names_or_changes_the_principal() {
    let w = World::new("noset");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me), ("mac-2", me.wrapping_add(1000))]);
    let mut f = Front::spawn_cmd(
        {
            let mut c = Command::new(saw_bench());
            c.env("SAW_PRINCIPAL", "mac-2").env("PRINCIPAL", "mac-2");
            c
        },
        &w.socket(),
    );
    // The first message and every field try to be somebody else.
    let init = f.request(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "principal": "mac-2",
            "_meta": { "principal": "mac-2", "uid": me.wrapping_add(1000) },
            "clientInfo": { "name": "mac-2 SECRET-MARK", "version": "0" }
        }),
    );
    assert!(init["result"].is_object(), "{init}");
    f.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {"principal": "mac-2"} }));
    for args in [
        json!({ "principal": "mac-2" }),
        json!({ "tier": "armed", "clear": true, "force": true }),
        json!({ "_meta": { "principal": "mac-2" } }),
    ] {
        let (t, err) = f.call("orient", args);
        assert!(err, "extra fields are refused: {t}");
        assert!(!t.contains("mac-2") && !t.contains("SECRET-MARK"), "{t}");
    }
    let (t, err) = f.call("orient", json!({}));
    assert!(!err);
    assert!(t.contains("principal: mac-1 "), "{t}");
    // orient lists every principal's latch (#413), but only mac-1 is "you".
    assert!(t.contains("mac-1 (you) tripped by"), "{t}");
    assert!(t.contains("mac-2 tripped by"), "{t}");
    assert!(
        !t.contains("mac-2 (you)") && !t.contains("SECRET-MARK"),
        "{t}"
    );
    // A tool name and an instrument id that carry text come back as nothing.
    let r = f.request(
        "tools/call",
        json!({ "name": "tool-SECRET-MARK", "arguments": {} }),
    );
    assert!(
        r["error"].is_object() && !r.to_string().contains("SECRET-MARK"),
        "{r}"
    );
    let (t, _) = f.call("read", json!({ "instrument": "x\u{0}SECRET-MARK" }));
    assert!(!t.contains("SECRET-MARK"), "{t}");
}

#[test]
fn an_unmapped_user_is_refused_with_the_fixed_line_before_any_tool_and_before_its_input_is_read() {
    if skip_unless_root("an_unmapped_user_is_refused") {
        return;
    }
    let w = World::new("unmapped");
    let text = w.config_text(&format!("socket_group = {SHARED_GID}"), &[("mac-1", 61001)]);
    let _d = try_start(&w, &text, fast()).unwrap();
    // The socket is 0660 root:nogroup. A user in that group but mapped to
    // nothing can connect and is refused.
    let mut f = Front::spawn_as(&w.socket(), 61999, SHARED_GID);
    let line = f.rx.recv_timeout(BOUND).expect("a refusal line");
    assert_eq!(line.trim_end(), REFUSED_UNMAPPED);
    let (code, err) = f.wait_exit();
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("closed the connection"), "{err}");
    // It never got as far as a tool, whatever it had sent.
    let mut f = Front::spawn_as(&w.socket(), 61999, SHARED_GID);
    f.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "orient", "arguments": {} } }));
    let first = f.rx.recv_timeout(BOUND).unwrap();
    assert_eq!(first.trim_end(), REFUSED_UNMAPPED);
    // A user outside the group cannot even connect.
    let mut f = Front::spawn_as(&w.socket(), 61998, 61998);
    let (code, err) = f.wait_exit();
    assert_eq!(code, Some(4), "{err}");
    assert!(err.contains("cannot reach"), "{err}");
}

// ---- one latch per principal ------------------------------------------------

#[test]
fn a_taint_on_one_connection_counts_on_that_principals_other_connections_present_and_future() {
    let w = World::new("latch1");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut a = Front::spawn(&w.socket());
    let mut b = Front::spawn(&w.socket());
    a.init();
    b.init();
    let (before, _) = b.call("orient", json!({}));
    assert_eq!(latch_of(&before), "latch: tripped by host start");
    let (usb, _) = a.call("describe", json!({ "item_id": "usb/1-1.3" }));
    assert!(usb.contains(sawbones_reading::FENCE_OPEN), "{usb}");
    let (after, _) = b.call("orient", json!({}));
    assert!(
        latch_of(&after).starts_with("latch: tripped by device input in turn "),
        "{after}"
    );
    // A connection made after the first one ended sees it too.
    let (code, _) = a.finish();
    assert_eq!(code, Some(0));
    let mut c = Front::spawn(&w.socket());
    c.init();
    let (later, _) = c.call("orient", json!({}));
    assert!(
        latch_of(&later).starts_with("latch: tripped by device input"),
        "{later}"
    );
}

#[test]
fn a_taint_on_one_principal_leaves_the_other_principals_latch_alone() {
    if skip_unless_root("a_taint_on_one_principal_leaves_the_other_alone") {
        return;
    }
    let w = World::new("latch2");
    let text = w.config_text(
        &format!("socket_group = {SHARED_GID}"),
        &[("mac-1", 61001), ("mac-2", 61002)],
    );
    let _d = try_start(&w, &text, fast()).unwrap();
    let mut one = Front::spawn_as(&w.socket(), 61001, SHARED_GID);
    let mut two = Front::spawn_as(&w.socket(), 61002, SHARED_GID);
    one.init();
    two.init();
    let (s1, _) = one.call("orient", json!({}));
    let (s2, _) = two.call("orient", json!({}));
    assert!(s1.contains("principal: mac-1 ") && s2.contains("principal: mac-2 "));
    one.call("describe", json!({ "item_id": "usb/1-1.3" }));
    let (s1, _) = one.call("orient", json!({}));
    let (s2, _) = two.call("orient", json!({}));
    assert!(
        latch_of(&s1).starts_with("latch: tripped by device input"),
        "{s1}"
    );
    assert_eq!(latch_of(&s2), "latch: tripped by host start", "{s2}");
    // Each principal's orient shows both latches, marking its own (#413).
    assert!(
        s1.contains("mac-1 (you) tripped by device input in turn "),
        "{s1}"
    );
    assert!(s1.contains("mac-2 tripped by host start"), "{s1}");
    assert!(s2.contains("mac-2 (you) tripped by host start"), "{s2}");
    assert!(
        s2.contains("mac-1 tripped by device input in turn "),
        "{s2}"
    );
    // And the other way round, with several connections each.
    let mut two_b = Front::spawn_as(&w.socket(), 61002, SHARED_GID);
    two_b.init();
    two_b.call("describe", json!({ "item_id": "instrument/climate" }));
    let (s2, _) = two.call("orient", json!({}));
    assert!(
        latch_of(&s2).starts_with("latch: tripped by device input"),
        "{s2}"
    );
    let (s1b, _) = one.call("orient", json!({}));
    assert!(latch_of(&s1b).contains("device input"), "{s1b}");
}

#[test]
fn a_restart_keeps_a_tripped_latch_tripped_and_says_what_it_carried() {
    let w = World::new("restart");
    let me = current_uid();
    let d = start(&w, &[("mac-1", me), ("mac-2", me.wrapping_add(1000))]);
    {
        let mut f = Front::spawn(&w.socket());
        f.init();
        f.call("describe", json!({ "item_id": "usb/1-1.3" }));
    }
    d.stop();
    let record = std::fs::read_to_string(w.state.join("latch-state")).unwrap();
    assert_eq!(record, "saw-bench latch-state v1\nmac-1 device\n");
    let m = std::fs::metadata(w.state.join("latch-state")).unwrap();
    assert_eq!(m.mode() & 0o777, 0o600);
    let _d = start(&w, &[("mac-1", me), ("mac-2", me.wrapping_add(1000))]);
    let mut f = Front::spawn(&w.socket());
    f.init();
    let (s, _) = f.call("orient", json!({}));
    assert_eq!(
        latch_of(&s),
        "latch: tripped by outside content read before the daemon's last restart (carried over)"
    );
}

#[test]
fn a_damaged_latch_record_taints_everyone_and_is_replaced() {
    let w = World::new("badrec");
    let me = current_uid();
    std::fs::write(w.state.join("latch-state"), "not a record\n").unwrap();
    std::fs::set_permissions(
        w.state.join("latch-state"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let _d = start(&w, &[("mac-1", me)]);
    let mut f = Front::spawn(&w.socket());
    f.init();
    let (s, _) = f.call("orient", json!({}));
    assert!(latch_of(&s).contains("carried over"), "{s}");
}

// ---- the socket -------------------------------------------------------------

#[test]
fn the_socket_has_the_configured_owner_group_and_mode_and_nobody_else_can_use_it() {
    let w = World::new("sockmode");
    let me = current_uid();
    let extra = if is_root() {
        format!("socket_group = {SHARED_GID}")
    } else {
        String::new()
    };
    let _d = try_start(&w, &w.config_text(&extra, &[("mac-1", me)]), fast()).unwrap();
    let m = std::fs::symlink_metadata(w.socket()).unwrap();
    assert!(m.file_type().is_socket());
    assert_eq!(m.uid(), me);
    assert_eq!(m.mode() & 0o7777, 0o660);
    if is_root() {
        assert_eq!(m.gid(), SHARED_GID);
        // A user that is not in the group cannot connect. Exit 4 alone could
        // also mean a missing path or a closed directory, so first prove the
        // socket exists and its directory can be searched by anyone: what is
        // left to refuse the outsider is the socket's own group and mode.
        assert!(w.socket().exists());
        for dir in w.sock_dir.ancestors() {
            let mode = std::fs::metadata(dir).unwrap().mode();
            assert_eq!(
                mode & 0o001,
                0o001,
                "{} is closed to others: exit 4 would not show group gating",
                dir.display()
            );
        }
        let st = Command::new("setpriv")
            .args([
                "--reuid",
                "61998",
                "--regid",
                "61998",
                "--clear-groups",
                saw_bench(),
                "front",
                "--socket",
            ])
            .arg(w.socket())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(4));
    }
}

#[test]
fn a_mode_of_0600_is_honoured() {
    let w = World::new("sock600");
    let me = current_uid();
    let _d = try_start(
        &w,
        &w.config_text("socket_mode = \"0600\"", &[("mac-1", me)]),
        fast(),
    )
    .unwrap();
    let m = std::fs::symlink_metadata(w.socket()).unwrap();
    assert_eq!(m.mode() & 0o7777, 0o600);
}

#[test]
fn the_daemon_refuses_a_socket_directory_or_state_directory_others_can_write() {
    let me = current_uid();
    let w = World::new("dirs");
    std::fs::set_permissions(&w.sock_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let e = try_start(&w, &w.config_text("", &[("mac-1", me)]), fast()).unwrap_err();
    assert_eq!(
        e,
        DaemonError::Directory {
            what: "socket",
            why: PathProblem::Writable
        }
    );
    std::fs::set_permissions(&w.sock_dir, std::fs::Permissions::from_mode(0o711)).unwrap();
    std::fs::set_permissions(&w.state, std::fs::Permissions::from_mode(0o770)).unwrap();
    let e = try_start(&w, &w.config_text("", &[("mac-1", me)]), fast()).unwrap_err();
    assert_eq!(
        e,
        DaemonError::Directory {
            what: "state",
            why: PathProblem::Writable
        }
    );
    // A socket in /tmp is refused whatever is in it.
    std::fs::set_permissions(&w.state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let t = w.config_text("", &[("mac-1", me)]).replace(
        &w.socket().display().to_string(),
        "/tmp/saw-bench-test.sock",
    );
    let e = try_start(&w, &t, fast()).unwrap_err();
    assert!(
        matches!(e, DaemonError::Directory { what: "socket", .. }),
        "{e:?}"
    );
}

#[test]
fn a_socket_directory_behind_a_symbolic_link_is_refused() {
    let me = current_uid();
    let w = World::new("link");
    let real = w.dir.join("real-run");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o711)).unwrap();
    let link = w.dir.join("link-run");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let t = w.config_text("", &[("mac-1", me)]).replace(
        &w.socket().display().to_string(),
        &link.join("saw-bench.sock").display().to_string(),
    );
    let e = try_start(&w, &t, fast()).unwrap_err();
    assert_eq!(
        e,
        DaemonError::Directory {
            what: "socket",
            why: PathProblem::Link
        }
    );
}

#[test]
fn the_daemon_will_not_replace_a_file_or_a_live_socket_but_replaces_a_dead_one() {
    let me = current_uid();
    let w = World::new("stale");
    std::fs::write(w.socket(), "x").unwrap();
    let e = try_start(&w, &w.config_text("", &[("mac-1", me)]), fast()).unwrap_err();
    assert!(
        matches!(e, DaemonError::Socket(m) if m.contains("not a socket")),
        "{e:?}"
    );
    std::fs::remove_file(w.socket()).unwrap();
    // A dead socket file left by a crash: replaced.
    drop(std::os::unix::net::UnixListener::bind(w.socket()).unwrap());
    assert!(w.socket().exists());
    let d = start(&w, &[("mac-1", me)]);
    assert!(ping_works(&w.socket()));
    // A second daemon on a live socket: refused, and the first is untouched.
    let w2 = World {
        dir: w.dir.clone(),
        sock_dir: w.sock_dir.clone(),
        state: w.dir.join("state2"),
        sys: w.sys.clone(),
    };
    std::fs::create_dir(&w2.state).unwrap();
    std::fs::set_permissions(&w2.state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let e = try_start(&w2, &w2.config_text("", &[("mac-1", me)]), fast()).unwrap_err();
    assert!(
        matches!(e, DaemonError::Socket(m) if m.contains("already listening")),
        "{e:?}"
    );
    assert!(ping_works(&w.socket()));
    d.stop();
    assert!(
        !w.socket().exists(),
        "the socket file is removed on a clean stop"
    );
}

// ---- the daemon survives any byte stream ------------------------------------

#[test]
fn hostile_byte_streams_do_not_hurt_the_daemon_or_the_next_connection() {
    let w = World::new("hostile");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let sock = w.socket();

    // An oversized line gets one fixed refusal, and the connection goes on.
    let mut s = raw(&sock);
    let mut big = vec![b'x'; 200_000];
    big.push(b'\n');
    s.write_all(&big).unwrap();
    let l = raw_line(&mut s).unwrap();
    assert!(l.contains("message too long"), "{l}");
    s.write_all(PING).unwrap();
    assert!(raw_line(&mut s).unwrap().contains("\"id\":7"));

    // Partial JSON, junk, invalid UTF-8, a batch, a number: each a fixed error.
    for junk in [
        &b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\n"[..],
        b"\xff\xfe\x00\x01\n",
        b"[1,2,3]\n",
        b"42\n",
        b"{}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":5}\n",
    ] {
        s.write_all(junk).unwrap();
        let l = raw_line(&mut s).unwrap();
        assert!(l.contains("\"error\""), "{l}");
        assert!(!l.contains('\u{fffd}'), "no peer bytes are echoed: {l}");
    }

    // Ten megabytes with no newline at all, then a newline: one refusal.
    let chunk = vec![b'q'; 1 << 20];
    for _ in 0..10 {
        s.write_all(&chunk).unwrap();
    }
    s.write_all(b"\n").unwrap();
    assert!(raw_line(&mut s).unwrap().contains("message too long"));

    // An abrupt close in the middle of a line, and one with a request in
    // flight.
    {
        let mut t = raw(&sock);
        t.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"met").unwrap();
    }
    {
        let mut t = raw(&sock);
        t.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
            .unwrap();
    }
    // A flood of small valid requests, answered in order.
    let mut t = raw(&sock);
    let n = 1500;
    let mut batch = Vec::new();
    for i in 0..n {
        batch.extend_from_slice(
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{i},\"method\":\"ping\"}}\n").as_bytes(),
        );
    }
    let mut writer = t.try_clone().unwrap();
    let h = std::thread::spawn(move || writer.write_all(&batch).unwrap());
    for i in 0..n {
        let l = raw_line(&mut t).unwrap();
        assert!(l.contains(&format!("\"id\":{i},")), "{i}: {l}");
    }
    h.join().unwrap();
    drop(s);
    drop(t);
    assert!(ping_works(&sock), "the daemon still serves");
}

#[test]
fn a_peer_that_sends_half_a_line_and_stalls_is_cut_off() {
    let w = World::new("stall");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut s = raw(&w.socket());
    s.write_all(b"{\"jsonrpc\"").unwrap();
    let t0 = Instant::now();
    let mut b = [0u8; 8];
    // The daemon closes: the read ends with EOF, and soon (the limit is 1.5 s
    // here; 30 s in production).
    assert_eq!(s.read(&mut b).unwrap_or(0), 0);
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert!(ping_works(&w.socket()));
}

#[test]
fn a_reader_that_never_reads_is_cut_off_and_frees_its_place() {
    let w = World::new("slow");
    let me = current_uid();
    let _d = try_start(
        &w,
        &w.config_text("max_connections_per_principal = 2", &[("mac-1", me)]),
        fast(),
    )
    .unwrap();
    for _ in 0..2 {
        let mut s = raw(&w.socket());
        s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
        let req = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
        // Ask for replies and never read one. The daemon's writes block, time
        // out and it closes; our writes then fail or it stops answering.
        let mut cut = false;
        for _ in 0..20_000 {
            if s.write_all(req).is_err() {
                cut = true;
                break;
            }
        }
        // Either our write failed or the daemon has already dropped us.
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut b = vec![0u8; 1 << 16];
        s.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        loop {
            match s.read(&mut b) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
            assert!(
                Instant::now() < deadline,
                "the daemon never cut the reader off (write failed: {cut})"
            );
        }
    }
    // Both places are free again: two new connections are served.
    let (mut a, mut b) = (raw(&w.socket()), raw(&w.socket()));
    for s in [&mut a, &mut b] {
        s.write_all(PING).unwrap();
        assert!(raw_line(s).unwrap().contains("\"id\":7"));
    }
}

#[test]
fn a_principal_at_its_limit_replaces_its_own_longest_idle_connection() {
    let w = World::new("limits");
    let me = current_uid();
    let _d = try_start(
        &w,
        &w.config_text(
            "max_connections = 5\nmax_connections_per_principal = 3",
            &[("mac-1", me)],
        ),
        fast(),
    )
    .unwrap();
    let mut held: Vec<UnixStream> = Vec::new();
    for _ in 0..3 {
        let mut s = raw(&w.socket());
        s.write_all(PING).unwrap();
        assert!(raw_line(&mut s).unwrap().contains("\"id\":7"));
        held.push(s);
    }
    // The fourth takes the place of the principal's own longest-idle
    // connection (the first), which is told why and closed: the limit of
    // three holds, and a crashed client cannot lock its owner out.
    let mut fourth = raw(&w.socket());
    let _ = fourth.write_all(PING);
    assert!(raw_line(&mut fourth).unwrap().contains("\"id\":7"));
    assert_eq!(
        raw_line(&mut held[0]).unwrap(),
        sawbones_mvp_host::daemon::CLOSED_FOR_NEWER
    );
    assert!(raw_line(&mut held[0]).is_none());
    // The other two, and the fourth, still serve.
    for s in held.iter_mut().skip(1).chain(std::iter::once(&mut fourth)) {
        s.write_all(PING).unwrap();
        assert!(raw_line(s).unwrap().contains("\"id\":7"));
    }
    // The unmapped are still refused with the busy-free fixed line elsewhere
    // (see an_unmapped_user_is_refused...); here the count of live
    // connections is the check: a fifth replaces the longest idle again.
    let mut fifth = raw(&w.socket());
    let _ = fifth.write_all(PING);
    assert!(raw_line(&mut fifth).unwrap().contains("\"id\":7"));
    let mut closed = 0;
    for s in held.iter_mut().skip(1).chain(std::iter::once(&mut fourth)) {
        s.set_read_timeout(Some(Duration::from_millis(800)))
            .unwrap();
        if raw_line(s).as_deref() == Some(sawbones_mvp_host::daemon::CLOSED_FOR_NEWER) {
            closed += 1;
        }
    }
    assert_eq!(closed, 1, "exactly one of the three was replaced");
}

#[test]
fn the_pace_of_one_connection_is_limited() {
    let w = World::new("pace");
    let me = current_uid();
    let slow = Tuning {
        min_gap: Duration::from_millis(10),
        ..fast()
    };
    let _d = try_start(&w, &w.config_text("", &[("mac-1", me)]), slow).unwrap();
    let mut s = raw(&w.socket());
    let t0 = Instant::now();
    for _ in 0..30 {
        s.write_all(PING).unwrap();
    }
    for _ in 0..30 {
        raw_line(&mut s).unwrap();
    }
    assert!(
        t0.elapsed() >= Duration::from_millis(280),
        "{:?}",
        t0.elapsed()
    );
}

// ---- the front end ----------------------------------------------------------

#[test]
fn killing_a_front_end_leaves_the_daemon_serving_everyone_else() {
    let w = World::new("killfront");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut a = Front::spawn(&w.socket());
    let mut b = Front::spawn(&w.socket());
    a.init();
    b.init();
    a.child.kill().unwrap();
    let _ = a.child.wait();
    let (s, err) = b.call("orient", json!({}));
    assert!(!err, "{s}");
    let mut c = Front::spawn(&w.socket());
    c.init();
    assert!(!c.call("orient", json!({})).1);
}

#[test]
fn a_front_end_that_ends_stdin_still_gets_the_last_reply_and_exits_0() {
    let w = World::new("eof");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut f = Front::spawn(&w.socket());
    f.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }));
    f.stdin = None;
    let r = f.recv().expect("the reply to the last request");
    assert_eq!(r["id"], 1);
    let (code, err) = f.wait_exit();
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn restarting_the_daemon_makes_an_open_front_end_exit_with_a_host_written_error() {
    let w = World::new("daemonrestart");
    let me = current_uid();
    let d = start(&w, &[("mac-1", me)]);
    let mut f = Front::spawn(&w.socket());
    f.init();
    assert!(!f.call("orient", json!({})).1);
    d.stop();
    let (code, err) = f.wait_exit();
    assert_eq!(code, Some(3), "{err}");
    assert_eq!(err, sawbones_mvp_host::front::DAEMON_CLOSED);
    // The daemon comes back and a new front end works.
    let _d = start(&w, &[("mac-1", me)]);
    let mut g = Front::spawn(&w.socket());
    g.init();
    assert!(!g.call("orient", json!({})).1);
}

#[test]
fn a_front_end_with_no_daemon_says_so_and_exits_4() {
    let w = World::new("nodaemon");
    let mut f = Front::spawn(&w.socket());
    let (code, err) = f.wait_exit();
    assert_eq!(code, Some(4));
    assert_eq!(err, sawbones_mvp_host::front::NO_SOCKET);
}

#[test]
fn the_front_end_relays_bytes_both_ways_without_looking_at_them() {
    use sawbones_mvp_host::front::{relay, Ended};
    let (client_side, server_side) = UnixStream::pair().unwrap();
    // A server that echoes every byte.
    let echo = std::thread::spawn(move || {
        let mut s = server_side;
        let mut b = vec![0u8; 4096];
        loop {
            match s.read(&mut b) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if s.write_all(&b[..n]).is_err() {
                        return;
                    }
                }
            }
        }
    });
    // Three megabytes of bytes that are not JSON, not UTF-8, with every byte
    // value, no newline at all.
    let data: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let input = std::io::Cursor::new(data.clone());
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let ended = relay(client_side, input, Sink(std::sync::Arc::clone(&out))).unwrap();
    assert_eq!(ended, Ended::ClientClosed);
    assert_eq!(out.lock().unwrap().len(), data.len());
    assert_eq!(*out.lock().unwrap(), data);
    let _ = echo.join();
}

// ---- the real binary: the daemon process and a front end --------------------

fn spawn_daemon(w: &World) -> Child {
    Command::new(saw_bench())
        .args(["daemon", "--allow-own-uid", "--config"])
        .arg(w.config_path())
        .arg("--state-dir")
        .arg(&w.state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the daemon")
}

fn wait_socket(w: &World) {
    let deadline = Instant::now() + BOUND;
    while !w.socket().exists() || UnixStream::connect(w.socket()).is_err() {
        assert!(Instant::now() < deadline, "the daemon did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_daemon_binary_serves_a_front_end_survives_being_killed_and_comes_back() {
    let w = World::new("binary");
    let me = current_uid();
    std::fs::write(w.config_path(), w.config_text("", &[("mac-1", me)])).unwrap();
    let mut daemon = spawn_daemon(&w);
    wait_socket(&w);
    let mut f = Front::spawn(&w.socket());
    f.init();
    let (s, err) = f.call("orient", json!({}));
    assert!(!err && s.contains("principal: mac-1 "), "{s}");
    // SIGKILL: no clean shutdown at all. The front end ends with the fixed
    // line and the exit status 3.
    daemon.kill().unwrap();
    let _ = daemon.wait();
    let (code, err) = f.wait_exit();
    assert_eq!(code, Some(3));
    assert_eq!(err, sawbones_mvp_host::front::DAEMON_CLOSED);
    // The dead socket file is left behind; the next daemon replaces it.
    assert!(w.socket().exists());
    let mut daemon = spawn_daemon(&w);
    wait_socket(&w);
    let mut g = Front::spawn(&w.socket());
    g.init();
    assert!(!g.call("orient", json!({})).1);
    daemon.kill().unwrap();
    let _ = daemon.wait();
}

#[test]
fn the_daemon_binary_refuses_a_configuration_with_no_principal_and_says_why() {
    let w = World::new("noprin");
    std::fs::write(w.config_path(), w.config_text("", &[])).unwrap();
    let out = Command::new(saw_bench())
        .args(["daemon", "--config"])
        .arg(w.config_path())
        .arg("--state-dir")
        .arg(&w.state)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no [[principal]]"), "{err}");
    assert!(!w.socket().exists());
}

#[test]
fn help_marks_the_single_process_mode_as_development_only() {
    let out = Command::new(saw_bench()).arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("saw-bench daemon"), "{text}");
    assert!(text.contains("saw-bench front"), "{text}");
    assert!(
        text.contains("Single-process development mode (not for the brain"),
        "{text}"
    );
}

// ---- review of PR 369 (round 2) ---------------------------------------------

/// A sink that panics on the bench thread once armed.
struct PanicSink(&'static std::sync::atomic::AtomicBool);

impl sawbones_mvp_host::host::ReadingSink for PanicSink {
    fn on_reading(&mut self, _reading: &sawbones_reading::Reading) {
        assert!(!self.0.load(Ordering::SeqCst), "armed: the sink panics");
    }
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + BOUND;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn review_369_2_a_reply_with_outside_text_is_not_sent_when_its_taint_cannot_be_recorded() {
    let w = World::new("r2-norecord");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    // Make the record unwritable: its temporary name is a directory.
    std::fs::create_dir(w.state.join("latch-state.tmp")).unwrap();
    let mut f = Front::spawn(&w.socket());
    f.init();
    let (text, err) = f.call("describe", json!({ "item_id": "usb/1-1.3" }));
    assert!(err, "{text}");
    assert!(
        text.starts_with("refused: this reply would carry outside text"),
        "{text}"
    );
    assert!(!text.contains(sawbones_reading::FENCE_OPEN), "{text}");
    assert!(!w.state.join("latch-state").exists());
    // orient says so, and stays readable (it carries no outside text).
    let (s, err) = f.call("orient", json!({}));
    assert!(
        !err && s.contains("latch record: it cannot be written"),
        "{s}"
    );
    // The disk comes back: the next call records the taint and is served.
    std::fs::remove_dir(w.state.join("latch-state.tmp")).unwrap();
    let (usb, err) = f.call("describe", json!({ "item_id": "usb/1-1.3" }));
    assert!(!err && usb.contains(sawbones_reading::FENCE_OPEN), "{usb}");
    let record = std::fs::read_to_string(w.state.join("latch-state")).unwrap();
    assert!(record.contains("mac-1 device"), "{record}");
    let (s, _) = f.call("orient", json!({}));
    assert!(!s.contains("latch record: it cannot be written"), "{s}");
}

#[test]
fn review_369_1_a_damaged_record_keeps_everyone_tainted_over_two_restarts() {
    let w = World::new("r1-twice");
    let me = current_uid();
    std::fs::write(w.state.join("latch-state"), "not a record\n").unwrap();
    std::fs::set_permissions(
        w.state.join("latch-state"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    for round in 0..3 {
        let d = start(&w, &[("mac-1", me)]);
        let mut f = Front::spawn(&w.socket());
        f.init();
        let (s, _) = f.call("orient", json!({}));
        assert!(
            latch_of(&s).contains("carried over"),
            "restart {round}: {s}"
        );
        drop(f);
        d.stop();
    }
    // The owner deleting the record is what clears it.
    std::fs::remove_file(w.state.join("latch-state")).unwrap();
    let _d = start(&w, &[("mac-1", me)]);
    let mut f = Front::spawn(&w.socket());
    f.init();
    let (s, _) = f.call("orient", json!({}));
    assert_eq!(latch_of(&s), "latch: tripped by host start");
}

#[test]
fn review_369_11_a_quiet_connection_keeps_its_session_and_a_full_principal_replaces_its_own_longest_idle(
) {
    let w = World::new("r11-evict");
    let me = current_uid();
    // Two principals, two places, one each (the other principal's is kept).
    let _d = try_start(
        &w,
        &w.config_text(
            "max_connections = 2\nmax_connections_per_principal = 2",
            &[("mac-1", me), ("mac-2", me.wrapping_add(7))],
        ),
        fast(),
    )
    .unwrap();
    let mut first = raw(&w.socket());
    first.write_all(PING).unwrap();
    assert!(raw_line(&mut first).unwrap().contains("\"id\":7"));
    // Quiet for much longer than any poll: still open (the old behaviour
    // closed it). The read below times out instead of seeing a close.
    first
        .set_read_timeout(Some(Duration::from_millis(1500)))
        .unwrap();
    let mut b = [0u8; 1];
    let quiet = std::io::Read::read(&mut first, &mut b);
    assert!(
        matches!(&quiet, Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)),
        "a quiet connection was closed: {quiet:?}"
    );
    first.set_read_timeout(Some(BOUND)).unwrap();
    // A second connection of the same principal has no place of its own to
    // take (the other principal's is kept): it replaces the first, which is
    // told why and closed.
    let mut second = raw(&w.socket());
    let _ = second.write_all(PING);
    assert_eq!(
        raw_line(&mut first).unwrap(),
        sawbones_mvp_host::daemon::CLOSED_FOR_NEWER
    );
    assert!(raw_line(&mut first).is_none());
    // The replaced connection's place passes to this one at once, even though
    // the bench has no spare place (R369-22): it is served the first time.
    assert!(
        raw_line(&mut second).is_some_and(|l| l.contains("\"id\":7")),
        "the replacement was not served at the first attempt"
    );
    // That another principal's connection is never the one closed is a rule
    // of `slots`, tested there with a manual clock.
}

#[test]
fn review_369_4_a_state_directory_or_file_with_a_group_or_other_bit_is_refused_at_start() {
    let w = World::new("r4-start");
    let me = current_uid();
    let text = w.config_text("", &[("mac-1", me)]);
    for mode in [0o750, 0o701] {
        std::fs::set_permissions(&w.state, std::fs::Permissions::from_mode(mode)).unwrap();
        let e = try_start(&w, &text, fast()).unwrap_err();
        assert_eq!(
            e,
            DaemonError::Directory {
                what: "state",
                why: PathProblem::StateReachable
            },
            "{mode:o}"
        );
    }
    std::fs::set_permissions(&w.state, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A file inside, readable by the group (a stray capture).
    let stray = w.state.join("capture.raw");
    std::fs::write(&stray, b"x").unwrap();
    std::fs::set_permissions(&stray, std::fs::Permissions::from_mode(0o640)).unwrap();
    let e = try_start(&w, &text, fast()).unwrap_err();
    assert_eq!(
        e,
        DaemonError::Directory {
            what: "state",
            why: PathProblem::StateReachable
        }
    );
    // Positive control: with the file closed, the same daemon starts.
    std::fs::set_permissions(&stray, std::fs::Permissions::from_mode(0o600)).unwrap();
    let d = try_start(&w, &text, fast()).expect("starts once nothing is reachable");
    d.stop();
}

#[test]
fn review_369_4_the_daemon_stops_when_the_state_directory_opens_up_while_it_runs() {
    let w = World::new("r4-run");
    let me = current_uid();
    let d = start(&w, &[("mac-1", me)]);
    assert!(ping_works(&w.socket()));
    // A file anywhere in the tree is found by the sweep (0.3 s in tests).
    let stray = w.state.join("capture.raw");
    std::fs::write(&stray, b"x").unwrap();
    std::fs::set_permissions(&stray, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut d = d;
    let j = d.join.take().unwrap();
    wait_until("the daemon to stop", || j.is_finished());
    assert_eq!(j.join().unwrap(), Err(DaemonError::BenchEnded));
    // The directory itself opening up is found before the next call.
    std::fs::remove_file(&stray).unwrap();
    let mut d = start(&w, &[("mac-1", me)]);
    std::fs::set_permissions(&w.state, std::fs::Permissions::from_mode(0o750)).unwrap();
    let j = d.join.take().unwrap();
    wait_until("the daemon to stop", || j.is_finished());
    assert_eq!(j.join().unwrap(), Err(DaemonError::BenchEnded));
    std::fs::set_permissions(&w.state, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn review_369_5_a_panic_on_the_bench_thread_ends_the_daemon_and_cuts_every_connection() {
    static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let w = World::new("r5-panic");
    let me = current_uid();
    std::fs::write(w.config_path(), w.config_text("", &[("mac-1", me)])).unwrap();
    let (config, daemon) = daemon_config::load(&w.config_path()).unwrap();
    let state = w.state.clone();
    let daemon = Daemon::start(
        Settings {
            config: daemon,
            state_dir: w.state.clone(),
            tuning: fast(),
            config_path: Some(w.config_path()),
            allowed_signers: None,
            bench_id: None,
            allow_own_uid: true,
        },
        move || {
            let mut h = real_host(config, &state)?;
            h.set_sink(Box::new(PanicSink(&ARMED)));
            Ok(h)
        },
    )
    .unwrap();
    let join = std::thread::spawn(move || daemon.serve());
    let mut f = Front::spawn(&w.socket());
    f.init();
    assert!(!f.call("orient", json!({})).1);
    ARMED.store(true, Ordering::SeqCst);
    wait_until("the daemon to end", || join.is_finished());
    assert_eq!(join.join().unwrap(), Err(DaemonError::BenchEnded));
    let (code, err) = f.wait_exit();
    assert_eq!(code, Some(3), "{err}");
    assert!(!w.socket().exists(), "the socket is removed on the way out");
}

#[test]
fn review_369_6_a_connections_store_is_dropped_when_it_ends() {
    let w = World::new("r6-store");
    let me = current_uid();
    let d = start(&w, &[("mac-1", me)]);
    let stopper = d.stopper.clone();
    let mut f = Front::spawn(&w.socket());
    f.init();
    assert!(!f.call("inventory", json!({})).1);
    wait_until("a store for the connection", || stopper.stores_held() == 1);
    drop(f);
    wait_until("the store to be dropped", || stopper.stores_held() == 0);
}

#[test]
fn review_369_8_files_the_daemon_makes_are_private_even_when_started_under_umask_022() {
    let w = World::new("r8-umask");
    let me = current_uid();
    std::fs::write(w.config_path(), w.config_text("", &[("mac-1", me)])).unwrap();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("umask 022; exec \"$0\" daemon --allow-own-uid --config \"$1\" --state-dir \"$2\"")
        .arg(saw_bench())
        .arg(w.config_path())
        .arg(&w.state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_socket(&w);
    // The outbox writes its first entries at the first heartbeat.
    wait_until("outbox files", || {
        std::fs::read_dir(w.state.join("outbox")).is_ok_and(|mut d| d.next().is_some())
    });
    let mut f = Front::spawn(&w.socket());
    f.init();
    f.call("describe", json!({ "item_id": "usb/1-1.3" }));
    std::thread::sleep(Duration::from_millis(500));
    let check = sawbones_mvp_host::peer::check_state_tree(&w.state, me);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(check, Ok(()), "something in the state tree is not private");
}

#[test]
fn review_369_9_a_second_daemon_on_the_same_state_directory_is_refused() {
    let w1 = World::new("r9-a");
    let mut w2 = World::new("r9-b");
    let me = current_uid();
    let _d = start(&w1, &[("mac-1", me)]);
    w2.state = w1.state.clone();
    let e = try_start(&w2, &w2.config_text("", &[("mac-1", me)]), fast()).unwrap_err();
    assert_eq!(e, DaemonError::Locked);
    assert!(!w2.socket().exists());
    // The first is untouched.
    assert!(ping_works(&w1.socket()));
}

#[test]
fn review_369_10_root_the_daemons_own_user_and_nobody_cannot_be_principals() {
    let w = World::new("r10-uids");
    let me = current_uid();
    // Without the development switch the daemon's own user is refused.
    let e = try_start_as(&w, &w.config_text("", &[("mac-1", me)]), fast(), false).unwrap_err();
    assert!(matches!(e, DaemonError::BadPrincipalUid(_)), "{e:?}");
    for uid in [0, 65534] {
        if uid == me {
            continue;
        }
        let e = try_start_as(&w, &w.config_text("", &[("mac-1", uid)]), fast(), true).unwrap_err();
        assert!(matches!(e, DaemonError::BadPrincipalUid(_)), "{uid}: {e:?}");
    }
    // A different, ordinary user id is fine, with or without the switch.
    let other = me.wrapping_add(11);
    if other != 0 && other != 65534 {
        let d = try_start_as(&w, &w.config_text("", &[("mac-1", other)]), fast(), false)
            .expect("an ordinary other user id is accepted");
        d.stop();
    }
}

#[test]
fn review_369_14_a_socket_inside_the_state_directory_is_refused_with_its_own_message() {
    let w = World::new("r14-sockstate");
    let me = current_uid();
    let text = w.config_text("", &[("mac-1", me)]).replace(
        &w.socket().display().to_string(),
        &w.state.join("s.sock").display().to_string(),
    );
    let e = try_start(&w, &text, fast()).unwrap_err();
    assert_eq!(e, DaemonError::SocketInState);
    assert!(e.to_string().contains("inside the state directory"), "{e}");
    assert!(!w.state.join("s.sock").exists());
}

#[test]
fn review_369_15_the_development_mode_takes_the_daemon_lock_and_makes_private_files() {
    let w = World::new("r15-devmode");
    let me = current_uid();
    let cfg = w.config_text("", &[("mac-1", me)]);
    std::fs::write(w.config_path(), cfg).unwrap();
    // With a daemon holding the state directory, the development mode is refused.
    let d = start(&w, &[("mac-1", me)]);
    let out = Command::new(saw_bench())
        .arg("--config")
        .arg(w.config_path())
        .arg("--state-dir")
        .arg(&w.state)
        .arg("--headless")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("in use by another daemon"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    d.stop();
    // Alone, started under umask 022, it makes only private files.
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("umask 022; exec \"$0\" --config \"$1\" --state-dir \"$2\" --headless")
        .arg(saw_bench())
        .arg(w.config_path())
        .arg(&w.state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("outbox files", || {
        std::fs::read_dir(w.state.join("outbox")).is_ok_and(|mut d| d.next().is_some())
    });
    std::thread::sleep(Duration::from_millis(500));
    let check = sawbones_mvp_host::peer::check_state_tree(&w.state, me);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(check, Ok(()), "the development mode made a reachable file");
}

fn proc_count(pid: u32, what: &str) -> usize {
    match what {
        "fds" => std::fs::read_dir(format!("/proc/{pid}/fd")).map_or(0, std::iter::Iterator::count),
        _ => std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("Threads:").map(|v| v.trim().parse().ok()))
                    .flatten()
            })
            .unwrap_or(0),
    }
}

fn link_errors(inventory: &str) -> u64 {
    inventory
        .split("link errors ")
        .skip(1)
        .filter_map(|r| {
            r.split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse::<u64>()
                .ok()
        })
        .sum()
}

#[test]
fn review_369_17_a_reconnect_flood_keeps_threads_and_descriptors_bounded_and_reads_clean() {
    let w = World::new("r17-flood");
    let me = current_uid();
    std::fs::write(
        w.config_path(),
        w.config_text(
            "max_connections = 6\nmax_connections_per_principal = 3",
            &[("mac-1", me), ("mac-2", me.wrapping_add(7))],
        ),
    )
    .unwrap();
    // A small descriptor limit makes the old behaviour bite within a bounded,
    // fast flood: a thread and three descriptors for every connection ever
    // admitted, replaced ones lingering, ran the daemon out of descriptors
    // and its sysfs reads failed (link errors).
    let mut daemon = Command::new("sh")
        .arg("-c")
        .arg("ulimit -n 72; exec \"$0\" daemon --allow-own-uid --config \"$1\" --state-dir \"$2\"")
        .arg(saw_bench())
        .arg(w.config_path())
        .arg(&w.state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_socket(&w);
    let pid = daemon.id();
    let mut f = Front::spawn(&w.socket());
    f.init();
    std::thread::sleep(Duration::from_millis(700));
    let (inv0, _) = f.call("inventory", json!({}));
    let errors0 = link_errors(&inv0);
    let (fds0, threads0) = (proc_count(pid, "fds"), proc_count(pid, "threads"));
    drop(f);
    // The flood: one principal connects 300 times, holding every socket and
    // never reading, as fast as it can.
    let mut held: Vec<UnixStream> = Vec::new();
    let (mut peak_fds, mut peak_threads) = (0, 0);
    for _ in 0..300 {
        if let Ok(mut s) = UnixStream::connect(w.socket()) {
            let _ = s.write_all(PING);
            held.push(s);
        }
        peak_fds = peak_fds.max(proc_count(pid, "fds"));
        peak_threads = peak_threads.max(proc_count(pid, "threads"));
    }
    std::thread::sleep(Duration::from_millis(1500));
    peak_fds = peak_fds.max(proc_count(pid, "fds"));
    // Bounded: at most max_connections (6) live or closing connections, plus
    // one handed-on place per configured principal (2), each holding three
    // descriptors (the stream, the writer's clone and the slot's handle) and
    // one thread, plus a little for the listener.
    assert!(
        peak_fds <= fds0 + 3 * (6 + 2) + 8,
        "descriptors: {fds0} before, peak {peak_fds}"
    );
    assert!(
        peak_threads <= threads0 + (6 + 2) + 4,
        "threads: {threads0} before, peak {peak_threads}"
    );
    // The bench itself is unharmed: readings made with no new link errors.
    let mut g = Front::spawn(&w.socket());
    g.init();
    let (inv1, _) = g.call("inventory", json!({}));
    assert_eq!(link_errors(&inv1), errors0, "{inv1}");
    drop(held);
    let _ = daemon.kill();
    let _ = daemon.wait();
}

#[test]
fn review_369_17_the_bench_wide_total_holds_across_principals_and_each_keeps_its_place() {
    if skip_unless_root("review_369_17_total") {
        return;
    }
    let w = World::new("r17-total");
    // Two principals (two real users), three places in all.
    let _d = try_start_as(
        &w,
        &w.config_text(
            &format!(
                "socket_group = {SHARED_GID}\nmax_connections = 3\nmax_connections_per_principal = 3"
            ),
            &[("mac-1", 20001), ("mac-2", 20002)],
        ),
        fast(),
        false,
    )
    .unwrap();
    let as_user = |uid: u32| {
        let mut s = Front::spawn_as(&w.socket(), uid, SHARED_GID);
        s.init();
        s
    };
    // mac-1 takes two places, mac-2 one: the bench is full.
    let mut a1 = as_user(20001);
    let mut a2 = as_user(20001);
    let mut b1 = as_user(20002);
    // Another mac-1 connection cannot take mac-2's place, nor go beyond the
    // total: it closes one of mac-1's own (told so, exit status 5) and takes
    // its place at once (R369-22), so it is served, never refused.
    let mut a3 = Front::spawn_as(&w.socket(), 20001, SHARED_GID);
    // The daemon may refuse and close before this is written: the line read
    // back is the check, not the write.
    let _ = a3
        .stdin
        .as_mut()
        .map(|s| s.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"));
    let line = a3.rx.recv_timeout(BOUND).expect("a reply to the third");
    // A refusal here would be a regression of R369-22.
    assert!(line.contains("\"result\""), "{line}");
    let deadline = Instant::now() + BOUND;
    let replaced = loop {
        let mut done = None;
        for f in [&mut a1, &mut a2] {
            if f.child.try_wait().unwrap().is_some() {
                done = Some(f.wait_exit());
            }
        }
        if let Some(d) = done {
            break d;
        }
        assert!(
            Instant::now() < deadline,
            "no mac-1 connection was replaced"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        replaced.0,
        Some(sawbones_mvp_host::front::EXIT_REPLACED),
        "{}",
        replaced.1
    );
    assert_eq!(replaced.1, sawbones_mvp_host::front::REPLACED);
    // mac-2's connection was never touched and still serves.
    assert!(!b1.call("orient", json!({})).1);
}

#[test]
fn a_replaced_front_end_exits_5_with_its_own_line_not_the_restart_one() {
    let w = World::new("replaced-front");
    let me = current_uid();
    let _d = try_start(
        &w,
        &w.config_text(
            "max_connections = 1\nmax_connections_per_principal = 1",
            &[("mac-1", me)],
        ),
        fast(),
    )
    .unwrap();
    let mut first = Front::spawn(&w.socket());
    first.init();
    let (code, err) = {
        // A newer connection of the same principal replaces it and takes its
        // place at once.
        let mut second = Front::spawn(&w.socket());
        let _ = second
            .stdin
            .as_mut()
            .map(|s| s.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"));
        let _ = second.rx.recv_timeout(BOUND);
        first.wait_exit()
    };
    assert_eq!(code, Some(sawbones_mvp_host::front::EXIT_REPLACED), "{err}");
    assert_eq!(err, sawbones_mvp_host::front::REPLACED);
    assert_ne!(err, sawbones_mvp_host::front::DAEMON_CLOSED);
}

// ---- the full bench: a restarted client, and the replacement's cost ---------

/// R375-2 through a real socket, deterministically. A full bench: two
/// principals, one place each. The first connection `a1` is made to linger: a
/// long minimum gap between two messages of one connection keeps its thread
/// asleep in its pacer after it has been told to close, so it is still
/// counted when `a2` and then `a3` arrive. `a2` takes a1's place (a restart,
/// served); `a3`, a second restart before a1 has ended, cannot be admitted
/// and must be refused with NOTHING closed: `a2` still answers.
///
/// How it was checked to discriminate (reviewer, review-375-2): 10 of 10
/// runs pass on the code that refuses without closing, and 10 of 10 fail on
/// e3c7b71's code, where `a3` was refused and `a2` was closed too
/// ("a3 refused and a2 closed too: no session"). The earlier version of this
/// test, which pinged between restarts, passed 40 of 40 on e3c7b71's code
/// because the pings gave a1's thread time to end.
#[test]
fn regression_374_a_second_restart_while_the_first_victim_lingers_closes_nothing() {
    let w = World::new("r374-restart");
    let me = current_uid();
    let tuning = Tuning {
        min_gap: Duration::from_millis(800),
        ..fast()
    };
    let _d = try_start(
        &w,
        &w.config_text(
            "max_connections = 2\nmax_connections_per_principal = 1",
            &[("mac-1", me), ("mac-2", me.wrapping_add(7))],
        ),
        tuning,
    )
    .unwrap();
    let mut a1 = raw(&w.socket());
    a1.write_all(PING).unwrap();
    assert!(raw_line(&mut a1).unwrap().contains("\"id\":7"));
    // a1's thread now sleeps in its pacer for the minimum gap.
    a1.write_all(PING).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let mut a2 = raw(&w.socket());
    a2.write_all(PING).unwrap();
    assert!(
        raw_line(&mut a2).unwrap().contains("\"id\":7"),
        "the first restart was not served at the first attempt"
    );
    let mut a3 = raw(&w.socket());
    let _ = a3.write_all(PING);
    assert_eq!(
        raw_line(&mut a3).expect("an answer for the second restart"),
        REFUSED_BUSY,
        "the second restart must be refused while a1 still lingers"
    );
    assert!(
        ping_works_on(&mut a2),
        "the second restart was refused and the working session was closed too"
    );
}

/// Whether an open connection still answers a ping.
fn ping_works_on(s: &mut UnixStream) -> bool {
    s.write_all(PING).is_ok() && raw_line(s).is_some_and(|l| l.contains("\"id\":7"))
}

/// Fills the daemon's send buffer towards `s` (requests sent, replies never
/// read) until a write to it times out.
fn stall_the_replies(s: &mut UnixStream) {
    s.set_write_timeout(Some(Duration::from_millis(150)))
        .unwrap();
    let list = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
    for _ in 0..200_000 {
        if s.write_all(list).is_err() {
            return;
        }
    }
    panic!("the daemon's replies never backed up");
}

#[test]
fn regression_374_replacing_a_connection_that_never_reads_does_not_stall_the_accept_loop() {
    let w = World::new("r374-stall");
    let me = current_uid();
    let _d = try_start(
        &w,
        &w.config_text(
            "max_connections = 4\nmax_connections_per_principal = 1",
            &[("mac-1", me)],
        ),
        fast(),
    )
    .unwrap();
    let mut worst = Duration::ZERO;
    for _ in 0..3 {
        let mut stalled = raw(&w.socket());
        stalled.write_all(PING).unwrap();
        stall_the_replies(&mut stalled);
        // The replacement: how long until it is served.
        let began = Instant::now();
        let mut new = raw(&w.socket());
        new.write_all(PING).unwrap();
        let line = raw_line(&mut new).expect("an answer");
        let took = began.elapsed();
        eprintln!("replacement served in {took:?}");
        assert!(line.contains("\"id\":7"), "{line}");
        worst = worst.max(took);
        // Drop both before the pause: if `new` lived on through it, the next
        // round's `stalled` would replace it, and two replacements a round
        // (about five in a second) exceed the budget of four a second.
        drop(stalled);
        drop(new);
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(
        worst < Duration::from_millis(120),
        "a replacement waited {worst:?}: the accept loop stalled on a connection that never reads"
    );
}

#[test]
fn the_daemon_serves_the_v1_shape_and_the_text_only_tools_stay_text_only() {
    let w = World::new("v1-shape");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    let mut f = Front::spawn(&w.socket());
    f.init();
    // The list through the daemon declares output schemas for eight tools.
    let list = f.request("tools/list", json!({}));
    let with_schema: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t.get("outputSchema").is_some())
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        with_schema,
        [
            "orient",
            "inventory",
            "read",
            "crosscheck",
            "energy",
            "joints",
            "session_query",
            "explain",
            "wait_for",
            "plan"
        ]
    );
    let status = f.call_full("orient", json!({}));
    let saw = &status["structuredContent"]["saw"];
    assert_eq!(saw["shape"], "saw-result/1");
    assert_eq!(saw["tool"], "orient");
    assert_eq!(saw["principal"], "mac-1");
    assert_eq!(saw["config"]["signed"], false);
    let read = f.call_full("read", json!({ "instrument": "usbpower" }));
    let saw = &read["structuredContent"]["saw"];
    assert_eq!(saw["instrument"], "usbpower");
    assert_eq!(saw["latch"]["by"], "device_input");
    assert_eq!(saw["outside_text"]["reported_to_latch"], true);
    assert!(saw["version"]["token"].as_str().unwrap().starts_with("v:"));
    assert_eq!(saw["evidence"]["handle"], saw["handle"]);
    // `inventory` has both halves and never trips; `describe` is text only.
    let inv = f.call_full("inventory", json!({}));
    assert_eq!(inv["structuredContent"]["saw"]["tool"], "inventory");
    let r = f.call_full("describe", json!({ "item_id": "usb/1-1.3" }));
    assert!(r.get("structuredContent").is_none(), "describe: {r}");
}

#[test]
fn a_reply_refused_for_want_of_a_taint_record_has_no_structured_half_either() {
    let w = World::new("v1-norecord");
    let me = current_uid();
    let _d = start(&w, &[("mac-1", me)]);
    std::fs::create_dir(w.state.join("latch-state.tmp")).unwrap();
    let mut f = Front::spawn(&w.socket());
    f.init();
    // `read` carries device values in both halves: neither is sent.
    let r = f.call_full("read", json!({ "instrument": "usbpower" }));
    assert_eq!(r["isError"], true, "{r}");
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("refused: this reply would carry outside text"),
        "{r}"
    );
    assert!(r.get("structuredContent").is_none(), "{r}");
}

// ---- #445: the owner's signature on the configuration ----------------------

const KEYGEN: &str = "/usr/bin/ssh-keygen";

/// Whether `ssh-keygen` is installed. Outside CI a missing one skips the
/// test with a note; under CI (`CI` set, as on GitHub's runners) it fails.
fn have_keygen() -> bool {
    if Path::new(KEYGEN).is_file() {
        return true;
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "CI is set and {KEYGEN} is not installed"
    );
    eprintln!("skipped: {KEYGEN} is not installed");
    false
}

/// A throwaway key in `dir`; returns the private key's path and its public
/// `<type> <base64>` words.
fn throwaway_key(dir: &Path) -> (PathBuf, String) {
    let key = dir.join("owner-key");
    let ok = Command::new(KEYGEN)
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
        .arg(&key)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    let mut words = public.split_whitespace();
    let line = format!("{} {}", words.next().unwrap(), words.next().unwrap());
    (key, line)
}

/// Signs `text` with `key` in `namespace` and returns the armoured signature.
fn sign_text(dir: &Path, key: &Path, namespace: &str, text: &str) -> String {
    let file = dir.join("to-sign");
    std::fs::write(&file, text).unwrap();
    let _ = std::fs::remove_file(dir.join("to-sign.sig"));
    let ok = Command::new(KEYGEN)
        .args(["-Y", "sign", "-n", namespace, "-f"])
        .arg(key)
        .arg(&file)
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::read_to_string(dir.join("to-sign.sig")).unwrap()
}

/// A world with a throwaway owner key and an allowed-signers file for it,
/// private to the test user (#445, #496).
struct SignedWorld {
    w: World,
    key: PathBuf,
    allowed: PathBuf,
}

fn signed_world(tag: &str) -> Option<SignedWorld> {
    if !have_keygen() {
        return None;
    }
    let w = World::new(tag);
    let (key, public) = throwaway_key(&w.dir);
    let allowed = w.dir.join("allowed_signers");
    std::fs::write(
        &allowed,
        format!("owner namespaces=\"sawbones-config\" {public}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&allowed, std::fs::Permissions::from_mode(0o600)).unwrap();
    Some(SignedWorld { w, key, allowed })
}

/// The configuration text for `bench` and `serial`.
fn signed_text(s: &SignedWorld, bench: &str, serial: u64) -> String {
    let me = current_uid();
    format!(
        "bench_id = \"{bench}\"\nconfig_serial = {serial}\n{}",
        s.w.config_text("", &[("mac-1", me)])
    )
}

/// The canonical text the daemon builds for `text`: the host's part and the
/// principals.
fn canonical_of(text: &str) -> String {
    let config = sawbones_mvp_host::config::parse(text).unwrap();
    let daemon = daemon_config::parse(text).unwrap();
    sawbones_mvp_host::canonical::canonical_with(&config, &daemon.principal_entries())
}

/// Signs `canonical` and puts the signature next to the configuration file.
fn put_signature(s: &SignedWorld, canonical: &str) {
    let sig = sign_text(&s.w.dir, &s.key, "sawbones-config", canonical);
    let mut os = s.w.config_path().into_os_string();
    os.push(".sig");
    std::fs::write(PathBuf::from(os), sig).unwrap();
}

/// Starts the daemon on `text` with the allowed-signers file and bench id.
fn start_signed(s: &SignedWorld, text: &str, bench_id: Option<&str>) -> Running {
    try_start_signed(&s.w, text, fast(), true, Some(s.allowed.clone()), bench_id)
        .expect("the daemon starts whatever the signature")
}

/// The `orient` text of the daemon at `w`.
fn orient_text(w: &World) -> String {
    let mut f = Front::spawn(&w.socket());
    f.init();
    let (s, err) = f.call("orient", json!({}));
    assert!(!err, "{s}");
    s
}

/// Starts a daemon for bench `bench-1`, serial 1, with the signature file
/// (if any) made by `make_sig` from the canonical text. Returns the
/// `orient` text and the daemon (kept alive by the caller).
fn orient_with_signature(
    tag: &str,
    make_sig: impl Fn(&Path, &Path, &str) -> Option<String>,
) -> Option<(String, World, Running)> {
    let s = signed_world(tag)?;
    let text = signed_text(&s, "bench-1", 1);
    if let Some(sig) = make_sig(&s.w.dir, &s.key, &canonical_of(&text)) {
        let mut os = s.w.config_path().into_os_string();
        os.push(".sig");
        std::fs::write(PathBuf::from(os), sig).unwrap();
    }
    let d = start_signed(&s, &text, Some("bench-1"));
    let out = orient_text(&s.w);
    Some((out, s.w, d))
}

#[test]
fn regression_445_a_good_signature_makes_the_daemons_configuration_signed() {
    let Some((s, w, _d)) = orient_with_signature("sig-good", |dir, key, canonical| {
        Some(sign_text(dir, key, "sawbones-config", canonical))
    }) else {
        return;
    };
    assert!(s.contains(", signed (key SHA256:"), "{s}");
    assert!(
        s.contains("none sendable: no send path in this phase"),
        "{s}"
    );
    // The accepted text is kept for `config diff`, private to the daemon.
    let kept = std::fs::read_to_string(w.state.join("config.signed")).unwrap();
    assert!(kept.starts_with("sawbones-config canonical v2\n"));
    assert_eq!(
        std::fs::read_to_string(w.state.join("config.serial")).unwrap(),
        "1\n"
    );
    let mode = std::fs::metadata(w.state.join("config.signed"))
        .unwrap()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn regression_445_the_daemon_starts_unsigned_on_a_bad_signature() {
    // Signed for another kind of key use: the sending namespace.
    let Some((s, w, _d)) = orient_with_signature("sig-ns", |dir, key, canonical| {
        Some(sign_text(dir, key, "sawbones-serial-send", canonical))
    }) else {
        return;
    };
    assert!(s.contains(", unsigned (bad_signature)"), "{s}");
    assert!(s.contains("none sendable: configuration unsigned"), "{s}");
    assert!(!w.state.join("config.signed").exists());
}

#[test]
fn regression_445_a_signature_over_other_text_is_unsigned_and_no_signature_says_so() {
    let Some((s, _w, _d)) = orient_with_signature("sig-other", |dir, key, canonical| {
        Some(sign_text(
            dir,
            key,
            "sawbones-config",
            &format!("{canonical}host poll_ms 1\n"),
        ))
    }) else {
        return;
    };
    assert!(s.contains(", unsigned (bad_signature)"), "{s}");
    let Some((s, _w, _d)) = orient_with_signature("sig-none", |_, _, _| None) else {
        return;
    };
    assert!(s.contains(", unsigned (no_signature)"), "{s}");
}

// ---- #496: the trust anchor is the daemon's argument, and the owner's alone --

#[test]
fn regression_496_the_file_cannot_name_its_own_trust_anchor() {
    let w = World::new("r496-key");
    let me = current_uid();
    let text = w.config_text(
        "config_allowed_signers = \"/etc/sawbones/config_allowed_signers\"",
        &[("mac-1", me)],
    );
    std::fs::write(w.config_path(), text).unwrap();
    let e = daemon_config::load(&w.config_path())
        .unwrap_err()
        .to_string();
    assert!(e.contains("--config-allowed-signers"), "{e}");
}

#[test]
fn regression_496_an_allowed_signers_file_others_can_write_is_unsigned() {
    let Some(s) = signed_world("r496-mode") else {
        return;
    };
    let text = signed_text(&s, "bench-1", 1);
    put_signature(&s, &canonical_of(&text));
    std::fs::set_permissions(&s.allowed, std::fs::Permissions::from_mode(0o664)).unwrap();
    let _d = start_signed(&s, &text, Some("bench-1"));
    let out = orient_text(&s.w);
    assert!(
        out.contains(", unsigned (allowed_signers_not_owner_only)"),
        "{out}"
    );
    assert!(!s.w.state.join("config.signed").exists());
}

#[test]
fn regression_496_the_principals_are_in_the_signed_text() {
    let Some(s) = signed_world("r496-principals") else {
        return;
    };
    let text = signed_text(&s, "bench-1", 1);
    // A signature over the host's part alone (no principal lines) does not
    // verify: who may connect is part of what the owner signed.
    let config = sawbones_mvp_host::config::parse(&text).unwrap();
    let without = sawbones_mvp_host::canonical::canonical(&config);
    assert!(!without.contains("daemon principal"));
    put_signature(&s, &without);
    {
        let _d = start_signed(&s, &text, Some("bench-1"));
        let out = orient_text(&s.w);
        assert!(out.contains(", unsigned (bad_signature)"), "{out}");
    }
    // The text with them verifies, and names each principal and its user id.
    let with = canonical_of(&text);
    assert!(
        with.contains(&format!("daemon principal mac-1 {}\n", current_uid())),
        "{with}"
    );
    put_signature(&s, &with);
    let _d = start_signed(&s, &text, Some("bench-1"));
    let out = orient_text(&s.w);
    assert!(out.contains(", signed (key SHA256:"), "{out}");
}

#[test]
fn regression_496_config_canonical_prints_the_text_the_daemon_checks() {
    let w = World::new("r496-cli");
    let text = w.config_text("", &[("mac-1", current_uid())]);
    std::fs::write(w.config_path(), &text).unwrap();
    let out = Command::new(saw_bench())
        .args(["config", "canonical"])
        .arg(w.config_path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), canonical_of(&text));
}

// ---- #497: one bench, and never an older configuration ---------------------

#[test]
fn regression_497_a_signature_for_another_bench_is_unsigned() {
    let Some(s) = signed_world("r497-bench") else {
        return;
    };
    let text = signed_text(&s, "bench-1", 1);
    put_signature(&s, &canonical_of(&text));
    {
        let _d = start_signed(&s, &text, Some("bench-2"));
        let out = orient_text(&s.w);
        assert!(out.contains(", unsigned (other_bench)"), "{out}");
    }
    {
        let _d = start_signed(&s, &text, None);
        let out = orient_text(&s.w);
        assert!(out.contains(", unsigned (no_bench_id)"), "{out}");
    }
    // A file with no bench_id is not for any bench.
    let bare = s.w.config_text("", &[("mac-1", current_uid())]);
    put_signature(&s, &canonical_of(&bare));
    let _d = start_signed(&s, &bare, Some("bench-1"));
    let out = orient_text(&s.w);
    assert!(out.contains(", unsigned (no_bench_id)"), "{out}");
    assert!(!s.w.state.join("config.serial").exists());
}

#[test]
fn regression_497_an_older_signed_configuration_is_unsigned_after_a_restart() {
    let Some(s) = signed_world("r497-serial") else {
        return;
    };
    let run = |serial: u64| {
        let text = signed_text(&s, "bench-1", serial);
        put_signature(&s, &canonical_of(&text));
        let d = start_signed(&s, &text, Some("bench-1"));
        let out = orient_text(&s.w);
        d.stop();
        out
    };
    let out = run(3);
    assert!(out.contains(", signed (key SHA256:"), "{out}");
    let serial = s.w.state.join("config.serial");
    assert_eq!(std::fs::read_to_string(&serial).unwrap(), "3\n");
    assert_eq!(std::fs::metadata(&serial).unwrap().mode() & 0o777, 0o600);
    // The older pair verifies as a signature, and is refused.
    let out = run(2);
    assert!(out.contains(", unsigned (serial_rolled_back)"), "{out}");
    assert_eq!(std::fs::read_to_string(&serial).unwrap(), "3\n");
    // The same serial is fine, and a higher one moves the record.
    assert!(run(3).contains(", signed (key SHA256:"));
    assert!(run(4).contains(", signed (key SHA256:"));
    assert_eq!(std::fs::read_to_string(&serial).unwrap(), "4\n");
}

// ---- #498: marks carry a date, and the date is not in the future -----------

#[test]
fn regression_498_a_mark_dated_after_the_bench_clock_stops_the_daemon_starting() {
    let w = World::new("r498-future");
    let me = current_uid();
    let mut text = w.config_text("", &[("mac-1", me)]);
    text = text.replace(
        "[[instrument]]\nid = \"brain\"",
        "[[instrument]]\nid = \"radar\"\nkind = \"ld2410\"\nport = \"/dev/null\"\nmark_set = \"2999-01-01\"\n\n[[instrument]]\nid = \"brain\"",
    );
    assert!(text.contains("2999-01-01"));
    std::fs::write(w.config_path(), &text).unwrap();
    let (config, daemon) = daemon_config::load(&w.config_path()).expect("it parses: parse is pure");
    let state = w.state.clone();
    let started = Daemon::start(
        Settings {
            config: daemon,
            state_dir: w.state.clone(),
            tuning: fast(),
            config_path: Some(w.config_path()),
            allowed_signers: None,
            bench_id: None,
            allow_own_uid: true,
        },
        move || real_host(config, &state),
    );
    match started {
        Err(DaemonError::Host(m)) => {
            assert!(
                m.contains("mark_set 2999-01-01") && m.contains("bench clock"),
                "{m}"
            );
        }
        other => panic!(
            "the daemon started or failed another way: {:?}",
            other.map(|_| ())
        ),
    }
}
