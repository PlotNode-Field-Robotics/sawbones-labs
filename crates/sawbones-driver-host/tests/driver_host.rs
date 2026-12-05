//! The supervisor against the sim driver (#534): attach, serve, link
//! brokering, invoke, crash and restart, a hang past the deadline, a flood, an
//! oversized frame, a wrong manifest, an unsolicited write, close and detach.
//! Every test starts a real child through `saw-driver-launch`, with the real
//! stage-1 and stage-2 sandboxes, and runs in well under a few seconds.
#![cfg(target_os = "linux")]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sawbones_driver_host::simkit::{lenient_manifest, SIM_MANIFEST, SIM_NAME, SIM_VERSION};
use sawbones_driver_host::{
    sha256_hex, Admission, AdmitError, AdmittedDriver, HostLink, Limits, LinkSet, RemoteConfig,
    RemoteInstrument, RemoteState, ScpiMeterTable, SpawnSpec, StaticWriteCheck,
};
use sawbones_instrument::{
    ConfigChange, ConfigEffect, Configurable, HealthState, Instrument, InstrumentError,
    InstrumentKind, Link, ListenLink, ScriptedLink, Step,
};
use sawbones_reading::Ident;

const SIM: &str = env!("CARGO_BIN_EXE_saw-driver-sim");
const LAUNCHER: &str = env!("CARGO_BIN_EXE_saw-driver-launch");

/// A temporary directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "saw-driver-host-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A scripted link the test keeps a handle to, so it can see what was
/// written after the host took ownership.
#[derive(Clone)]
struct SharedLink(Arc<Mutex<ScriptedLink>>);

impl SharedLink {
    fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self(Arc::new(Mutex::new(ScriptedLink::new(steps))))
    }

    fn written(&self) -> Vec<u8> {
        self.0.lock().unwrap().written().to_vec()
    }
}

impl ListenLink for SharedLink {
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.0.lock().unwrap().read(buf, timeout)
    }
}

impl Link for SharedLink {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.lock().unwrap().write_all(bytes)
    }
}

struct Fixture {
    dir: TempDir,
    driver: Arc<AdmittedDriver>,
}

fn admission(dir: &TempDir) -> Admission {
    let manifest_path = dir.path().join("manifest.json");
    std::fs::write(&manifest_path, SIM_MANIFEST).unwrap();
    Admission {
        name: SIM_NAME.into(),
        version: SIM_VERSION.into(),
        exe_path: PathBuf::from(SIM),
        exe_sha256: sha256_hex(&std::fs::read(SIM).unwrap()),
        manifest_path,
        manifest_sha256: sha256_hex(SIM_MANIFEST.as_bytes()),
    }
}

fn fixture() -> Fixture {
    let dir = TempDir::new();
    let driver = Arc::new(AdmittedDriver::load(&admission(&dir)).unwrap());
    Fixture { dir, driver }
}

fn limits() -> Limits {
    Limits {
        startup_deadline: Duration::from_secs(10),
        request_deadline: Duration::from_secs(3),
        close_deadline: Duration::from_millis(500),
        restart_floor: Duration::from_millis(100),
        restart_cap: Duration::from_millis(400),
        ..Limits::default()
    }
}

fn instrument_with(
    fx: &Fixture,
    mode: &str,
    links: LinkSet,
    check: StaticWriteCheck,
    limits: Limits,
) -> RemoteInstrument {
    let work = fx.dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut config = RemoteConfig::new(
        Ident::new("sim1").unwrap(),
        InstrumentKind::Multimeter,
        Arc::clone(&fx.driver),
        SpawnSpec {
            launcher: PathBuf::from(LAUNCHER),
            work_dir: work,
            args: vec!["--mode".into(), mode.into()],
            spawner_socket: None,
        },
        links,
    );
    config.limits = limits;
    config.write_check = Box::new(check);
    RemoteInstrument::new(config).unwrap()
}

fn instrument(fx: &Fixture, mode: &str) -> RemoteInstrument {
    instrument_with(fx, mode, LinkSet::new(), StaticWriteCheck::new(), limits())
}

fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

fn change(value: &str) -> ConfigChange {
    ConfigChange {
        setting: Ident::new("function").unwrap(),
        value: Ident::new(value).unwrap(),
    }
}

#[test]
fn attach_and_serve() {
    let fx = fixture();
    let mut inst = instrument(&fx, "normal");
    assert_eq!(inst.state(), RemoteState::Starting);
    let identity = inst.identify().unwrap();
    assert!(identity.model.as_ref().unwrap().fenced().contains("SIM1"));
    assert_eq!(inst.state(), RemoteState::Serving);
    for n in 1..=2 {
        let obs = inst.poll().unwrap();
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].source_id.as_str(), "sim1/primary");
        assert_eq!(obs[0].value.text(), format!("{n}.5"));
    }
    assert_eq!(inst.health().state, HealthState::Ok);
    assert_eq!(inst.stats().starts, 1);
    assert_eq!(inst.stats().restarts, 0);
}

#[test]
fn a_link_is_brokered_both_ways() {
    let fx = fixture();
    let link = SharedLink::new([
        Step::Expect(b"*IDN?\n".to_vec()),
        Step::Reply(b"SIM,SIM1,0001,1.0\r\n".to_vec()),
    ]);
    let mut inst = instrument_with(
        &fx,
        "normal",
        LinkSet::new().with("port", HostLink::Serial(Box::new(link.clone()))),
        StaticWriteCheck::new().query(b"*IDN?\n"),
        limits(),
    );
    inst.identify().unwrap();
    let obs = inst.poll().unwrap();
    // The bytes the host read from its link reached the driver, which put
    // them in the observation's raw text.
    assert!(obs[0]
        .provenance
        .raw_payload
        .fenced()
        .contains("SIM,SIM1,0001"));
    // The write the driver asked for was built by the host.
    assert_eq!(link.written(), b"*IDN?\n");
}

#[test]
fn invoke_is_classed_by_the_manifest_and_binds_its_write() {
    let fx = fixture();
    let link = SharedLink::new([Step::Expect(b"CONF:res\n".to_vec())]);
    let mut inst = instrument_with(
        &fx,
        "normal",
        LinkSet::new().with("port", HostLink::Serial(Box::new(link.clone()))),
        StaticWriteCheck::new().stateful(b"CONF:res\n"),
        limits(),
    );
    inst.identify().unwrap();
    assert_eq!(
        inst.effect_of(&change("res")).unwrap(),
        ConfigEffect::AppliesStimulus
    );
    assert_eq!(
        inst.effect_of(&change("volt_dc")).unwrap(),
        ConfigEffect::InstrumentOnly
    );
    assert!(matches!(
        inst.effect_of(&change("curr_dc")),
        Err(InstrumentError::Unsupported(_))
    ));
    let outcome = inst.configure(&change("res")).unwrap();
    assert!(outcome.confirmed);
    assert_eq!(outcome.effect, ConfigEffect::AppliesStimulus);
    // The state-changing write passed because it came inside the invoke.
    assert_eq!(link.written(), b"CONF:res\n");
    assert_eq!(inst.stats().refused_writes, 0);
}

#[test]
fn an_unsolicited_write_is_refused_and_three_withhold_the_instrument() {
    let fx = fixture();
    let link = SharedLink::new([]);
    // The table allows the frame: it is the binding to an invoke that refuses.
    let mut inst = instrument_with(
        &fx,
        "unsolicited_write",
        LinkSet::new().with("port", HostLink::Serial(Box::new(link.clone()))),
        StaticWriteCheck::new().stateful(b"CONF:res\n"),
        limits(),
    );
    inst.identify().unwrap();
    inst.poll().unwrap();
    assert_eq!(inst.stats().refused_writes, 1);
    inst.poll().unwrap();
    assert_eq!(inst.stats().refused_writes, 2);
    assert!(link.written().is_empty(), "nothing reached the device");
    assert!(inst.poll().is_err());
    assert_eq!(inst.stats().refused_writes, 3);
    assert!(matches!(inst.state(), RemoteState::Withheld(_)));
    assert!(link.written().is_empty());
    assert!(inst.pid().is_none(), "the process was killed");
    assert!(matches!(inst.poll(), Err(InstrumentError::Rejected(_))));
}

#[test]
fn without_a_safety_table_no_write_passes() {
    let fx = fixture();
    let link = SharedLink::new([Step::Expect(b"*IDN?\n".to_vec())]);
    let mut inst = instrument_with(
        &fx,
        "normal",
        LinkSet::new().with("port", HostLink::Serial(Box::new(link.clone()))),
        StaticWriteCheck::new(),
        limits(),
    );
    inst.identify().unwrap();
    // The driver's query is refused, so its poll fails, and nothing is
    // written.
    assert!(inst.poll().is_err());
    assert!(link.written().is_empty());
    assert_eq!(inst.stats().refused_writes, 1);
}

#[test]
fn a_crash_is_restarted_with_back_off_and_counters_carry_over() {
    let fx = fixture();
    let mut inst = instrument(&fx, "crash");
    inst.identify().unwrap();
    let first_pid = inst.pid().unwrap();
    inst.poll().unwrap();
    inst.poll().unwrap();
    // The third read crashes the driver.
    assert!(matches!(inst.poll(), Err(InstrumentError::Io(_))));
    assert_eq!(inst.state(), RemoteState::Restarting);
    assert!(gone(first_pid));
    // Inside the back-off window nothing is started.
    assert!(inst.poll().is_err());
    assert_eq!(inst.stats().starts, 1);
    // After it, a new process serves again.
    let deadline = Instant::now() + Duration::from_secs(10);
    let obs = loop {
        match inst.poll() {
            Ok(obs) => break obs,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => panic!("never restarted: {e}"),
        }
    };
    assert_eq!(obs.len(), 1);
    assert_eq!(inst.stats().restarts, 1);
    assert_eq!(inst.stats().starts, 2);
    assert_ne!(inst.pid().unwrap(), first_pid);
    // The same counters, not a new set: two ok polls before, one after.
    assert_eq!(inst.health().ok, 3);
    assert!(inst.health().link_errors >= 1);
}

#[test]
fn a_hang_past_the_deadline_times_out_and_the_process_is_killed() {
    let fx = fixture();
    let mut inst = instrument_with(
        &fx,
        "hang",
        LinkSet::new(),
        StaticWriteCheck::new(),
        Limits {
            request_deadline: Duration::from_millis(300),
            ..limits()
        },
    );
    inst.identify().unwrap();
    let pid = inst.pid().unwrap();
    let started = Instant::now();
    let err = inst.poll().unwrap_err();
    let took = started.elapsed();
    assert!(matches!(err, InstrumentError::Timeout { .. }), "{err:?}");
    assert!(took >= Duration::from_millis(300), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert!(gone(pid));
    assert_eq!(inst.state(), RemoteState::Restarting);
    assert_eq!(inst.health().timeouts, 1);
}

#[test]
fn a_flood_is_rate_limited_and_does_not_stall_the_caller() {
    let fx = fixture();
    let mut inst = instrument_with(
        &fx,
        "flood",
        LinkSet::new(),
        StaticWriteCheck::new(),
        Limits {
            rate_per_sec: 50,
            rate_burst: 10,
            ..limits()
        },
    );
    inst.identify().unwrap();
    let started = Instant::now();
    // The reply still arrives behind five thousand log events.
    let obs = inst.poll().unwrap();
    assert_eq!(obs.len(), 1);
    assert!(started.elapsed() < Duration::from_secs(5));
    let stats = inst.stats();
    assert!(
        stats.dropped_rate_limited + stats.dropped_queue_full >= 4_000,
        "{stats:?}"
    );
    assert!(stats.log_lines < 1_000, "{stats:?}");
    assert!(inst.log_lines().len() <= Limits::default().log_lines);
}

#[test]
fn an_oversized_frame_kills_the_driver() {
    let fx = fixture();
    let mut inst = instrument(&fx, "oversized");
    inst.identify().unwrap();
    let pid = inst.pid().unwrap();
    let err = inst.poll().unwrap_err();
    assert!(matches!(err, InstrumentError::Malformed(_)), "{err:?}");
    assert!(gone(pid));
    assert!(inst.stats().protocol_faults >= 1);
    assert_eq!(inst.state(), RemoteState::Restarting);
}

#[test]
fn a_driver_describing_another_manifest_is_refused() {
    let fx = fixture();
    let mut inst = instrument(&fx, "wrong_manifest");
    let err = inst.identify().unwrap_err();
    assert!(matches!(err, InstrumentError::Rejected(_)), "{err:?}");
    assert!(matches!(inst.state(), RemoteState::Withheld(_)));
    assert!(inst.pid().is_none());
    // It is not started again.
    assert!(inst.identify().is_err());
    assert_eq!(inst.stats().starts, 1);
}

#[test]
fn a_driver_without_its_second_sandbox_is_refused() {
    let fx = fixture();
    let mut inst = instrument(&fx, "no_stage2");
    let err = inst.identify().unwrap_err();
    assert!(matches!(err, InstrumentError::Rejected(_)), "{err:?}");
    assert!(matches!(inst.state(), RemoteState::Withheld(_)));
    // The check is what refuses it: with the check off it is served.
    let mut lax = instrument_with(
        &fx,
        "no_stage2",
        LinkSet::new(),
        StaticWriteCheck::new(),
        Limits {
            require_stage2: false,
            ..limits()
        },
    );
    lax.identify().unwrap();
}

#[test]
fn an_observation_outside_the_manifest_is_dropped_and_counted() {
    let fx = fixture();
    let mut inst = instrument(&fx, "bad_observation");
    inst.identify().unwrap();
    let err = inst.poll().unwrap_err();
    assert!(matches!(err, InstrumentError::Malformed(_)), "{err:?}");
    assert_eq!(inst.stats().dropped_observations, 1);
    assert_eq!(inst.health().malformed, 1);
}

#[test]
fn a_driver_that_does_not_match_its_hashes_is_not_admitted() {
    let dir = TempDir::new();
    let good = admission(&dir);
    let mut bad = good.clone();
    bad.exe_sha256 = sha256_hex(b"something else");
    assert!(matches!(
        AdmittedDriver::load(&bad),
        Err(AdmitError::ExecutableHash)
    ));
    let mut bad = good.clone();
    bad.manifest_sha256 = sha256_hex(b"something else");
    assert!(matches!(
        AdmittedDriver::load(&bad),
        Err(AdmitError::ManifestHash)
    ));
    let mut bad = good.clone();
    bad.name = "someone.else".into();
    assert!(matches!(
        AdmittedDriver::load(&bad),
        Err(AdmitError::NameMismatch)
    ));
    assert!(AdmittedDriver::load(&good).is_ok());
}

#[test]
fn close_and_detach_stop_the_process() {
    let fx = fixture();
    let mut inst = instrument(&fx, "normal");
    inst.identify().unwrap();
    let pid = inst.pid().unwrap();
    inst.detach();
    assert!(gone(pid));

    let mut inst = instrument(&fx, "normal");
    inst.identify().unwrap();
    let pid = inst.pid().unwrap();
    inst.close();
    assert!(gone(pid));
    assert_eq!(inst.state(), RemoteState::Closed);
    assert!(inst.poll().is_err());
}

#[test]
fn regression_534_a_stimulus_frame_is_refused_in_a_running_invoke_even_with_a_lenient_manifest() {
    // The manifest lists CONF:res as instrument_only and the sim asks for it
    // inside a real invoke: the safety table refuses it anyway, nothing
    // reaches the device, and the refusal is counted.
    let dir = TempDir::new();
    let lenient = lenient_manifest();
    let manifest_path = dir.path().join("manifest.json");
    std::fs::write(&manifest_path, &lenient).unwrap();
    let driver = Arc::new(
        AdmittedDriver::load(&Admission {
            name: SIM_NAME.into(),
            version: SIM_VERSION.into(),
            exe_path: PathBuf::from(SIM),
            exe_sha256: sha256_hex(&std::fs::read(SIM).unwrap()),
            manifest_path,
            manifest_sha256: sha256_hex(lenient.as_bytes()),
        })
        .unwrap(),
    );
    let fx = Fixture { dir, driver };
    let link = SharedLink::new([]);
    let table = ScpiMeterTable::builtin().unwrap().also_governing(SIM_NAME);
    let work = fx.dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut config = RemoteConfig::new(
        Ident::new("sim1").unwrap(),
        InstrumentKind::Multimeter,
        Arc::clone(&fx.driver),
        SpawnSpec {
            launcher: PathBuf::from(LAUNCHER),
            work_dir: work,
            args: vec!["--mode".into(), "lenient".into()],
            spawner_socket: None,
        },
        LinkSet::new().with("port", HostLink::Serial(Box::new(link.clone()))),
    );
    config.limits = limits();
    config.write_check = Box::new(table);
    let mut inst = RemoteInstrument::new(config).unwrap();
    inst.identify().unwrap();
    assert!(inst.configure(&change("res")).is_err());
    assert_eq!(inst.stats().refused_writes, 1);
    assert!(link.written().is_empty(), "nothing reached the device");
}
