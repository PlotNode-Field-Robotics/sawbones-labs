//! The test rig: a fake bench on real pseudo-terminals and fake trees, the
//! real `saw-bench --config` binary against it, and an MCP client over
//! stdio that never waits without a bound.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use sawbones_bench_fakes::{FakeBench, Fault, Options};
use serde_json::{json, Value};

/// The longest any one MCP reply may take. The host polls on the thread
/// that serves MCP, and one stalled meter poll waits up to 4 empty reads
/// of 500 ms, so a reply can be late by about two seconds plus the poll's
/// own work. Ten seconds is the stated bound; a reply later than that is a
/// hang.
pub const REPLY_BOUND: Duration = Duration::from_secs(10);

/// The longest a test waits for the host to reach a state.
pub const STATE_BOUND: Duration = Duration::from_secs(45);

static NEXT: AtomicU64 = AtomicU64::new(0);

/// The path of the real `saw-bench` binary: the file next to the test's own
/// target directory, built first if it is missing.
fn saw_bench() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("SAW_BENCH_BIN") {
            return PathBuf::from(p);
        }
        let exe = std::env::current_exe().expect("current_exe");
        let profile_dir = exe
            .parent()
            .and_then(Path::parent)
            .expect("the target profile directory")
            .to_owned();
        let bin = profile_dir.join("saw-bench");
        // Always ask cargo: it does nothing when the binary is current for
        // this tree and rebuilds it when another branch sharing the target
        // directory overwrote it (#346 review). The profile is the test's own.
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut args = vec![
            "build",
            "--locked",
            "-p",
            "sawbones-mvp-host",
            "--bin",
            "saw-bench",
        ];
        if profile_dir.file_name().is_some_and(|n| n == "release") {
            args.push("--release");
        }
        let status = Command::new(cargo)
            .args(&args)
            .status()
            .expect("run cargo build for saw-bench");
        assert!(status.success(), "building saw-bench failed");
        assert!(bin.exists(), "saw-bench not found at {}", bin.display());
        bin
    })
}

/// Whether this run goes through the daemon and a front end instead of the
/// single-process `saw-bench --config`. `tests/faults_daemon.rs` runs every
/// test of `tests/faults.rs` that way, and `tests/write_checker_daemon.rs`
/// every test of `tests/write_checker.rs`; `SAW_BENCH_VIA_DAEMON=1` does the same
/// for any test binary that uses this rig.
pub fn via_daemon() -> bool {
    std::env::var_os("SAW_BENCH_VIA_DAEMON").is_some()
        || std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .is_some_and(|n| {
                n.starts_with("faults_daemon-") || n.starts_with("write_checker_daemon-")
            })
}

/// Which `saw-bench` the tests run and when it was built, for failure
/// messages: a binary that is not this tree's shows up here.
#[must_use]
pub fn bench_binary_note() -> String {
    let bin = saw_bench();
    let built = std::fs::metadata(bin)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map_or("unknown".to_owned(), |e| format!("{} s ago", e.as_secs()));
    format!("saw-bench binary {} built {built}", bin.display())
}

pub struct Rig {
    pub bench: FakeBench,
    dir: PathBuf,
    /// The process that holds the devices: `saw-bench --config`, or in the
    /// daemon path the daemon.
    child: Child,
    /// The front end, in the daemon path.
    front: Option<Child>,
    stdin: Option<ChildStdin>,
    rx: Receiver<String>,
    next: i64,
    /// Every host reply took at most this long so far.
    pub slowest_reply: Duration,
}

impl Rig {
    pub fn start(poll_ms: u64) -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let daemon = via_daemon();
        // The daemon refuses a directory that others can write, /tmp
        // included, so its bench lives under the target directory.
        let root = if daemon {
            let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
            if base.starts_with("/tmp")
                || base.starts_with("/var/tmp")
                || base.starts_with("/dev/shm")
            {
                // A world-writable place: the daemon would refuse it.
                let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/fake-daemon-tests");
                let _ = std::fs::create_dir_all(&p);
                std::fs::canonicalize(&p).unwrap_or(p)
            } else {
                base
            }
        } else {
            std::env::temp_dir()
        };
        let _ = std::fs::create_dir_all(&root);
        let dir = root.join(format!("sbf{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bench = FakeBench::create(&dir, &Options { poll_ms }).expect("create the fake bench");
        let (mut child, front) = if daemon {
            use std::os::unix::fs::MetadataExt;
            let uid = std::fs::metadata(&dir).expect("the bench directory").uid();
            let run = dir.join("r");
            std::fs::create_dir_all(&run).expect("the socket directory");
            let socket = run.join("s.sock");
            let mut text = std::fs::read_to_string(bench.config_path()).expect("the configuration");
            text.push_str(&format!(
                "\n[daemon]\nsocket = \"{}\"\n\n[[principal]]\nname = \"fake-1\"\nuid = {uid}\n",
                socket.display()
            ));
            let config = dir.join("daemon.toml");
            std::fs::write(&config, text).expect("write the daemon configuration");
            // The daemon wants a state directory nobody else can reach.
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(bench.state_dir(), std::fs::Permissions::from_mode(0o700))
                    .expect("close the state directory");
            }
            let daemon = Command::new(saw_bench())
                .arg("daemon")
                // The rig is the daemon's user and its client: development
                // mode lets that user be the principal.
                .arg("--allow-own-uid")
                .arg("--config")
                .arg(&config)
                .arg("--state-dir")
                .arg(bench.state_dir())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn saw-bench daemon");
            let deadline = Instant::now() + STATE_BOUND;
            while std::os::unix::net::UnixStream::connect(&socket).is_err() {
                assert!(
                    Instant::now() < deadline,
                    "the daemon did not start listening"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            let front = Command::new(saw_bench())
                .arg("front")
                .arg("--socket")
                .arg(&socket)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn saw-bench front");
            (daemon, Some(front))
        } else {
            let child = Command::new(saw_bench())
                .arg("--config")
                .arg(bench.config_path())
                .arg("--state-dir")
                .arg(bench.state_dir())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn saw-bench --config");
            (child, None)
        };
        // The MCP client talks to the front end in the daemon path and to
        // the host itself otherwise.
        let mut front = front;
        let talker = front.as_mut().unwrap_or(&mut child);
        let stdin = talker.stdin.take();
        let stdout = talker.stdout.take().expect("stdout");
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
        let mut rig = Rig {
            bench,
            dir,
            child,
            front,
            stdin,
            rx,
            next: 1,
            slowest_reply: Duration::ZERO,
        };
        let init = rig.request(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "fakes", "version": "0" } }),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "saw-bench", "{init}");
        rig.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        rig
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_string(message).unwrap();
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin
            .write_all(line.as_bytes())
            .expect("write to saw-bench");
        stdin.flush().expect("flush");
    }

    /// One request, and its reply within [`REPLY_BOUND`] or a panic that
    /// says the host hung.
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let started = Instant::now();
        let line = match self.rx.recv_timeout(REPLY_BOUND) {
            Ok(l) => l,
            Err(RecvTimeoutError::Timeout) => {
                panic!("HANG: no reply to {method} within {REPLY_BOUND:?}")
            }
            Err(RecvTimeoutError::Disconnected) => {
                let status = self.child.try_wait().ok().flatten();
                panic!("CRASH: saw-bench closed stdout (exit status {status:?})")
            }
        };
        self.slowest_reply = self.slowest_reply.max(started.elapsed());
        let v: Value = serde_json::from_str(&line).expect("a JSON reply");
        assert_eq!(v["id"], id, "{v}");
        v
    }

    /// Calls a tool; returns its text and whether it is an error result.
    pub fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let result = &reply["result"];
        assert!(result.is_object(), "{tool}: {reply}");
        (
            result["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
            result["isError"].as_bool().unwrap_or(false),
        )
    }

    /// The server's tool catalogue: the `tools` array of `tools/list`.
    pub fn tools_list(&mut self) -> Vec<Value> {
        let reply = self.request("tools/list", json!({}));
        reply["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("tools/list: {reply}"))
            .clone()
    }

    /// Calls a tool and returns the whole `result` object.
    pub fn call_result(&mut self, tool: &str, arguments: Value) -> Value {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let result = reply["result"].clone();
        assert!(result.is_object(), "{tool}: {reply}");
        result
    }

    pub fn status(&mut self) -> String {
        self.call("orient", json!({})).0
    }

    pub fn inventory(&mut self) -> Inventory {
        Inventory(self.call("inventory", json!({})).0)
    }

    /// `describe` on an instrument: its own words, fenced.
    pub fn describe(&mut self, id: &str) -> String {
        self.call("describe", json!({ "item_id": format!("instrument/{id}") }))
            .0
    }

    pub fn read(&mut self, instrument: &str) -> Reads {
        let (text, is_error) = self.call("read", json!({ "instrument": instrument }));
        Reads { text, is_error }
    }

    pub fn inject(&self, line: &str) {
        let fault = Fault::parse(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        self.bench
            .inject(&fault)
            .unwrap_or_else(|e| panic!("{line}: {e}"));
    }

    /// How the host process has the fake's pseudo-terminal open: the access
    /// mode bits of the open file description (`0` read-only, `2`
    /// read-write), from `/proc/<pid>/fdinfo`. `None` if the host does not
    /// have it open.
    pub fn host_access_mode(&self, link: &str) -> Option<u32> {
        let target = std::fs::canonicalize(self.dir.join(link)).ok()?;
        let fds = std::fs::read_dir(format!("/proc/{}/fd", self.child.id())).ok()?;
        for entry in fds.flatten() {
            if std::fs::read_link(entry.path()).ok().as_deref() != Some(target.as_path()) {
                continue;
            }
            let fd = entry.file_name();
            let info = std::fs::read_to_string(format!(
                "/proc/{}/fdinfo/{}",
                self.child.id(),
                fd.to_string_lossy()
            ))
            .ok()?;
            let flags = info.lines().find_map(|l| l.strip_prefix("flags:"))?;
            return u32::from_str_radix(flags.trim(), 8).ok().map(|f| f & 3);
        }
        None
    }

    /// Asserts the host process is still running.
    pub fn assert_alive(&mut self) {
        assert!(
            self.child.try_wait().expect("try_wait").is_none(),
            "CRASH: saw-bench exited"
        );
        if let Some(front) = self.front.as_mut() {
            assert!(
                front.try_wait().expect("try_wait").is_none(),
                "CRASH: saw-bench front exited"
            );
        }
    }

    /// Calls `inventory` until `done` holds, or panics after
    /// [`STATE_BOUND`] with the last inventory text.
    pub fn wait_inventory(&mut self, what: &str, done: impl Fn(&Inventory) -> bool) -> Inventory {
        let deadline = Instant::now() + STATE_BOUND;
        loop {
            let inv = self.inventory();
            if done(&inv) {
                return inv;
            }
            assert!(
                Instant::now() < deadline,
                "timed out ({STATE_BOUND:?}) waiting for: {what}\n{}",
                inv.0
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Waits until the instrument is serving.
    pub fn wait_serving(&mut self, id: &str) -> Inventory {
        self.wait_inventory(&format!("{id} serving"), |i| i.state(id) == "serving")
    }

    /// Waits until the instrument is withheld.
    pub fn wait_withheld(&mut self, id: &str) -> Inventory {
        self.wait_inventory(&format!("{id} withheld"), |i| {
            i.state(id).starts_with("withheld")
        })
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(front) = self.front.as_mut() {
            stop_child(front, Duration::from_secs(5));
        }
        // The daemon (stdin null) never exits on its own: no grace. The stdio host
        // exits on stdin EOF, so it gets time to write its profile (#383).
        let grace = if self.front.is_some() {
            Duration::ZERO
        } else {
            Duration::from_secs(5)
        };
        stop_child(&mut self.child, grace);
        let _ = std::fs::remove_dir_all(&self.dir);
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

/// The `inventory` text and what it says per instrument.
pub struct Inventory(pub String);

impl Inventory {
    fn header(&self, id: &str) -> Option<&str> {
        let prefix = format!("instrument {id} (");
        self.0.lines().find(|l| l.starts_with(&prefix))
    }

    /// The state phrase: `serving`, `withheld: ...`, `starting, ...`.
    pub fn state(&self, id: &str) -> &str {
        let h = self
            .header(id)
            .unwrap_or_else(|| panic!("no {id} in\n{}", self.0));
        h.split_once(" ms: ").expect("a state after the period").1
    }

    fn health_line(&self, id: &str) -> &str {
        let h = self.header(id).expect("instrument");
        let at = self.0.find(h).unwrap() + h.len();
        self.0[at..]
            .lines()
            .find(|l| l.trim_start().starts_with("health"))
            .expect("a health line")
    }

    /// One counter from the health line: `ok`, `timeouts`, `refused`,
    /// `malformed`, `link errors`, `failures in a row`.
    pub fn counter(&self, id: &str, name: &str) -> u64 {
        let line = self.health_line(id);
        let at = line
            .find(&format!("{name} "))
            .unwrap_or_else(|| panic!("{name} in {line}"));
        line[at + name.len() + 1..]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{name} in {line}"))
    }

    /// `opened N time(s)` and `re-identified N time(s)`.
    pub fn opened(&self, id: &str) -> u64 {
        self.counter(id, "opened")
    }

    pub fn reidentified(&self, id: &str) -> u64 {
        self.counter(id, "re-identified")
    }
}

/// One `read` result.
pub struct Reads {
    pub text: String,
    pub is_error: bool,
}

/// One reading line: `<source> <quantity> = <value> <unit> (<tier>), received T (N ms ago)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub stale: bool,
    pub source: String,
    pub quantity: String,
    pub value: String,
    pub tier: String,
    pub age_ms: u64,
}

impl Reads {
    pub fn lines(&self) -> Vec<Line> {
        let mut out = Vec::new();
        for raw in self.text.lines() {
            let (stale, l) = match raw.trim().strip_prefix("stale: ") {
                Some(rest) => (true, rest),
                None => (false, raw.trim()),
            };
            let Some((head, tail)) = l.split_once(" = ") else {
                continue;
            };
            let Some((source, quantity)) = head.split_once(' ') else {
                continue;
            };
            if !source.contains('/') || quantity.contains(' ') {
                continue;
            }
            let Some((value_unit, rest)) = tail.split_once(" (") else {
                continue;
            };
            let value = value_unit.split(' ').next().unwrap_or("").to_owned();
            let tier = rest.split(')').next().unwrap_or("").to_owned();
            let Some(age) = rest.rsplit_once('(').map(|(_, a)| a) else {
                continue;
            };
            let Some(age_ms) = age.split(" ms ago").next().and_then(|n| n.parse().ok()) else {
                continue;
            };
            out.push(Line {
                stale,
                source: source.to_owned(),
                quantity: quantity.to_owned(),
                value,
                tier,
                age_ms,
            });
        }
        out
    }

    pub fn line(&self, source: &str) -> Option<Line> {
        self.lines().into_iter().find(|l| l.source == source)
    }
}
