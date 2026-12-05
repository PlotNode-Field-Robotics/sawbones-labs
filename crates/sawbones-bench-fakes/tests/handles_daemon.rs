//! `rd-N` handles through the real daemon (#417): a handle is read over the
//! daemon's socket, the daemon is killed (SIGKILL: a crash with no chance to
//! flush) and started again on the same state directory, and the handle
//! resolves with the same evidence hash and the same statistics; the next
//! read gets a new number.

#![cfg(target_os = "linux")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use sawbones_bench_fakes::{Device, FakeBench, Fault, Options};
use sawbones_mvp_host::handles::INDEX_FILE;
use serde_json::{json, Value};

const STATE_BOUND: Duration = Duration::from_secs(45);

/// The path of the real `saw-bench` binary: `SAW_BENCH_BIN`, or the file next
/// to the test's own target directory, built first (cargo does nothing when
/// it is current for this tree).
fn saw_bench() -> PathBuf {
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
}

struct Daemon {
    child: Child,
}

impl Daemon {
    fn kill(mut self) {
        assert!(
            self.child.try_wait().expect("try_wait").is_none(),
            "CRASH: the daemon exited on its own"
        );
        self.child.kill().expect("kill the daemon");
        self.child.wait().expect("wait for the daemon");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        stop_child(&mut self.child, Duration::ZERO); // never exits on its own (stdin null)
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

struct Rig {
    bench: FakeBench,
    dir: PathBuf,
    config: PathBuf,
}

impl Rig {
    fn new() -> Self {
        // The daemon refuses a directory that others can write, /tmp
        // included, so the bench lives under the target directory.
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let root = if base.starts_with("/tmp")
            || base.starts_with("/var/tmp")
            || base.starts_with("/dev/shm")
        {
            let p =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/fake-daemon-tests");
            std::fs::create_dir_all(&p).expect("the test directory");
            std::fs::canonicalize(&p).expect("canonical test directory")
        } else {
            base
        };
        std::fs::create_dir_all(&root).expect("the test root");
        let dir = root.join(format!("handles{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bench = FakeBench::create(&dir, &Options { poll_ms: 50 }).expect("the fake bench");
        let uid = std::fs::metadata(&dir).expect("the bench directory").uid();
        let run = dir.join("r");
        std::fs::create_dir_all(&run).expect("the socket directory");
        let mut text = std::fs::read_to_string(bench.config_path()).expect("the configuration");
        text.push_str(&format!(
            "\n[daemon]\nsocket = \"{}\"\n\n[[principal]]\nname = \"fake-1\"\nuid = {uid}\n",
            run.join("s.sock").display()
        ));
        let config = dir.join("daemon.toml");
        std::fs::write(&config, text).expect("write the daemon configuration");
        std::fs::set_permissions(bench.state_dir(), std::fs::Permissions::from_mode(0o700))
            .expect("close the state directory");
        Rig { bench, dir, config }
    }

    fn start(&self) -> Daemon {
        // The socket of a killed daemon is left behind; the daemon removes
        // its own stale socket at start.
        let child = Command::new(saw_bench())
            .arg("daemon")
            .arg("--allow-own-uid")
            .arg("--config")
            .arg(&self.config)
            .arg("--state-dir")
            .arg(self.bench.state_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn saw-bench daemon");
        Daemon { child }
    }

    /// Makes the serial fakes what a killed daemon leaves behind on a real
    /// bench: a freshly opened device. The daemon marks each port exclusive
    /// (`TIOCEXCL`) and a SIGKILL never clears the mark. On a pseudo-terminal
    /// the mark outlives every open while the fake holds the master, so a
    /// second daemon that is not root is refused (`EBUSY`) and the serial
    /// instruments never come back. Unplugging and replugging gives a new
    /// pseudo-terminal, as a replugged adapter is a new tty. The sysfs fakes
    /// are plain files and need nothing. Fails unless both are plugged again.
    fn replug_serial(&self) {
        for device in [Device::Meter, Device::Radar] {
            self.bench.inject(&Fault::Unplug(device)).expect("unplug");
            self.wait_plugged(device, false);
            self.bench.inject(&Fault::Replug(device)).expect("replug");
            self.wait_plugged(device, true);
        }
    }

    fn wait_plugged(&self, device: Device, want: bool) {
        let deadline = Instant::now() + STATE_BOUND;
        while self.bench.plugged(device) != want {
            assert!(
                Instant::now() < deadline,
                "{device:?} did not become plugged={want}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One connection to the daemon's socket, speaking MCP lines.
struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: i64,
}

impl Client {
    fn connect(rig: &Rig) -> Self {
        let socket = rig.dir.join("r").join("s.sock");
        let deadline = Instant::now() + STATE_BOUND;
        let stream = loop {
            match UnixStream::connect(&socket) {
                Ok(s) => break s,
                Err(e) => {
                    assert!(
                        Instant::now() < deadline,
                        "the daemon is not listening: {e}"
                    );
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        };
        stream
            .set_read_timeout(Some(STATE_BOUND))
            .expect("a read timeout");
        let writer = stream.try_clone().expect("clone the socket");
        let mut c = Client {
            reader: BufReader::new(stream),
            writer,
            next: 1,
        };
        let init = c.request(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "fakes", "version": "0" } }),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "saw-bench", "{init}");
        c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        c
    }

    fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_string(message).expect("json");
        line.push('\n');
        self.writer.write_all(line.as_bytes()).expect("write");
        self.writer.flush().expect("flush");
        // The daemon paces one message per 10 ms per connection.
        std::thread::sleep(Duration::from_millis(15));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let mut line = String::new();
        self.reader.read_line(&mut line).expect("a reply");
        let v: Value = serde_json::from_str(&line).expect("a JSON reply");
        assert_eq!(v["id"], id, "{v}");
        v
    }

    /// The text of a tool call, and whether it is an error result.
    fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let r = &reply["result"];
        assert!(r.is_object(), "{tool}: {reply}");
        (
            r["content"][0]["text"].as_str().unwrap_or("").to_owned(),
            r["isError"].as_bool().unwrap_or(false),
        )
    }
}

fn handle_in(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|w| {
            w.strip_prefix("rd-")
                .is_some_and(|d| d.starts_with(|c: char| c.is_ascii_digit()))
        })
        .map(|w| w.trim_end_matches([';', ',', ':']).to_owned())
}

fn number(handle: &str) -> u64 {
    handle[3..].parse().expect("a handle number")
}

fn evidence(text: &str) -> String {
    text.lines()
        .find(|l| l.starts_with("evidence: "))
        .unwrap_or_else(|| panic!("no evidence line in: {text}"))
        .to_owned()
}

fn stats(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.contains(" reading(s) "))
        .map(str::to_owned)
        .collect()
}

/// #417: the real daemon, killed with no chance to flush and started again,
/// resolves a handle read before the kill with the same hash and the same
/// statistics, and never issues its number again.
#[test]
fn regression_417_a_handle_resolves_with_the_same_hash_after_the_daemon_is_killed_and_restarted() {
    let rig = Rig::new();
    let mut d = rig.start();
    let mut c = Client::connect(&rig);

    // Read until the meter has a reading and the daemon issues a handle.
    let deadline = Instant::now() + STATE_BOUND;
    let (handle, issued) = loop {
        let (text, err) = c.call("read", json!({ "instrument": "meter" }));
        if !err {
            if let Some(h) = handle_in(&text) {
                break (h, evidence(&text));
            }
        }
        assert!(
            d.child.try_wait().expect("try_wait").is_none(),
            "CRASH: the daemon exited"
        );
        assert!(Instant::now() < deadline, "no handle was issued: {text}");
        std::thread::sleep(Duration::from_millis(100));
    };
    let args = json!({ "handle": handle });

    // A new connection has no copy of it, so it is resolved from the index
    // and the store: it works once the readings are synced, which is also
    // what makes it survive the kill.
    let before = loop {
        let mut other = Client::connect(&rig);
        let (text, err) = other.call("session_query", args.clone());
        if !err {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "the handle never resolved: {text}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(evidence(&before), issued);
    assert!(!stats(&before).is_empty(), "{before}");
    let (status, _) = c.call("orient", json!({}));
    assert!(!status.contains("handles: not persisted"), "{status}");
    drop(c);

    // The index is private, as the daemon's tree check demands.
    let index = rig.bench.state_dir().join(INDEX_FILE);
    let m = std::fs::metadata(&index).expect("the handle index");
    assert!(m.is_file());
    assert_eq!(m.permissions().mode() & 0o777, 0o600);

    d.kill();
    rig.replug_serial();
    let mut d = rig.start();
    let mut c = Client::connect(&rig);
    let after = loop {
        let (text, err) = c.call("session_query", args.clone());
        if !err {
            break text;
        }
        assert!(
            d.child.try_wait().expect("try_wait").is_none(),
            "CRASH: the daemon exited"
        );
        assert!(
            Instant::now() < deadline + STATE_BOUND,
            "after the restart: {text}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(
        evidence(&after),
        issued,
        "the hash changed across the restart"
    );
    assert_eq!(stats(&after), stats(&before));

    // The next read gets a number past it.
    let next = loop {
        let (text, err) = c.call("read", json!({ "instrument": "meter" }));
        if !err {
            if let Some(h) = handle_in(&text) {
                break h;
            }
        }
        assert!(Instant::now() < deadline + STATE_BOUND, "{text}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(number(&next) > number(&handle), "{next} after {handle}");
    d.kill();
}
