//! The root spawner path (#534, step 2a), run in CI without root: a spawner
//! thread in the test process serves the real socket protocol, descriptor
//! passing and process watching, and starts the real launcher and sim driver
//! as the test's own user (`run_as: None`). What needs root is not proved
//! here: the switch to `saw-driver`, the cgroup limits, the socket's owner.
#![cfg(target_os = "linux")]

use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sawbones_driver_host::simkit::{SIM_MANIFEST, SIM_NAME, SIM_VERSION};
use sawbones_driver_host::spawner::{serve_connection, Ceiling, Live, SpawnerConfig};
use sawbones_driver_host::{
    sha256_hex, Admission, AdmittedDriver, Limits, LinkSet, RemoteConfig, RemoteInstrument,
    RemoteState, SpawnSpec,
};
use sawbones_instrument::{Instrument, InstrumentKind};
use sawbones_reading::Ident;

const SIM: &str = env!("CARGO_BIN_EXE_saw-driver-sim");
const LAUNCHER: &str = env!("CARGO_BIN_EXE_saw-driver-launch");

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "saw-spawner-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Starts a spawner thread on a socket in `dir`, for `allowed_uid`.
fn spawner(dir: &Path, allowed_uid: u32) -> PathBuf {
    let socket = dir.join("spawn.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let config = Arc::new(SpawnerConfig {
        allowed_uid,
        run_as: None,
        launcher: PathBuf::from(LAUNCHER),
        work_dir: dir.to_path_buf(),
        cgroup_root: None,
        ceiling: Ceiling::default(),
        max_children: 4,
    });
    let live = Arc::new(Live::default());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let (config, live) = (Arc::clone(&config), Arc::clone(&live));
            std::thread::spawn(move || serve_connection(conn, &config, &live));
        }
    });
    socket
}

fn instrument(dir: &Path, socket: &Path, mode: &str) -> RemoteInstrument {
    let manifest_path = dir.join("manifest.json");
    std::fs::write(&manifest_path, SIM_MANIFEST).unwrap();
    let driver = Arc::new(
        AdmittedDriver::load(&Admission {
            name: SIM_NAME.into(),
            version: SIM_VERSION.into(),
            exe_path: PathBuf::from(SIM),
            exe_sha256: sha256_hex(&std::fs::read(SIM).unwrap()),
            manifest_path,
            manifest_sha256: sha256_hex(SIM_MANIFEST.as_bytes()),
        })
        .unwrap(),
    );
    let mut config = RemoteConfig::new(
        Ident::new("sim1").unwrap(),
        InstrumentKind::Multimeter,
        driver,
        SpawnSpec {
            // Not used through the spawner: it has its own launcher.
            launcher: PathBuf::from("/nonexistent/launcher"),
            work_dir: dir.to_path_buf(),
            args: vec!["--mode".into(), mode.into()],
            spawner_socket: Some(socket.to_path_buf()),
        },
        LinkSet::new(),
    );
    config.limits = Limits {
        startup_deadline: Duration::from_secs(10),
        request_deadline: Duration::from_secs(2),
        close_deadline: Duration::from_millis(500),
        restart_floor: Duration::from_millis(100),
        restart_cap: Duration::from_millis(400),
        ..Limits::default()
    };
    RemoteInstrument::new(config).unwrap()
}

fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn me() -> u32 {
    rustix::process::getuid().as_raw()
}

#[test]
fn a_driver_started_through_the_spawner_serves_and_is_killed_on_close() {
    let dir = TempDir::new();
    let socket = spawner(&dir.0, me());
    let mut inst = instrument(&dir.0, &socket, "normal");
    inst.identify().unwrap();
    let pid = inst.pid().unwrap();
    assert_eq!(inst.state(), RemoteState::Serving);
    for n in 1..=2 {
        let obs = inst.poll().unwrap();
        assert_eq!(obs[0].value.text(), format!("{n}.5"));
    }
    inst.close();
    wait_until("the driver to be gone", || gone(pid));
}

#[test]
fn a_crash_is_seen_through_the_spawner_and_the_driver_restarts() {
    let dir = TempDir::new();
    let socket = spawner(&dir.0, me());
    let mut inst = instrument(&dir.0, &socket, "crash");
    inst.identify().unwrap();
    inst.poll().unwrap();
    inst.poll().unwrap();
    assert!(inst.poll().is_err(), "the driver exits on its third read");
    let first = inst.stats();
    assert_eq!(first.starts, 1);
    wait_until("the restart", || {
        inst.identify().is_ok() && inst.stats().restarts == 1
    });
    inst.close();
}

#[test]
fn a_hung_driver_is_killed_by_the_spawner() {
    let dir = TempDir::new();
    let socket = spawner(&dir.0, me());
    let mut inst = instrument(&dir.0, &socket, "hang");
    inst.identify().unwrap();
    let pid = inst.pid().unwrap();
    assert!(inst.poll().is_err(), "no answer by the deadline");
    wait_until("the hung driver to be killed", || gone(pid));
}

#[test]
fn dropping_the_instrument_kills_the_driver() {
    let dir = TempDir::new();
    let socket = spawner(&dir.0, me());
    let mut inst = instrument(&dir.0, &socket, "normal");
    inst.identify().unwrap();
    let pid = inst.pid().unwrap();
    drop(inst);
    wait_until("the driver to be gone", || gone(pid));
}

#[test]
fn a_spawner_for_another_user_starts_nothing() {
    let dir = TempDir::new();
    let socket = spawner(&dir.0, me().wrapping_add(1));
    let mut inst = instrument(&dir.0, &socket, "normal");
    assert!(inst.identify().is_err());
    assert!(inst.pid().is_none());
    assert_eq!(inst.state(), RemoteState::Restarting);
}

#[test]
fn a_missing_spawner_is_an_error_not_a_direct_start() {
    let dir = TempDir::new();
    let mut inst = instrument(&dir.0, &dir.0.join("nobody.sock"), "normal");
    assert!(inst.identify().is_err());
    assert!(inst.pid().is_none(), "no fallback to the daemon's own user");
}

#[test]
fn the_launcher_refuses_a_root_target_and_half_a_switch() {
    for args in [
        vec!["--uid", "0", "--gid", "0"],
        vec!["--uid", "12345"],
        vec!["--gid", "12345"],
    ] {
        let out = Command::new(LAUNCHER)
            .args(["--exec", "/proc/self/fd/0", "--name", "x"])
            .args(&args)
            .arg("--")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(70), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("--uid and --gid go together"), "{err}");
    }
}
