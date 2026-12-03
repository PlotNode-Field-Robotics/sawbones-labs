//! Linux tests against pseudo-terminal pairs. The port under test opens the
//! subsidiary side (`/dev/pts/N`); the test plays the device on the
//! controlling side. No real devices, no network, no sleeps; the only real
//! waits are timeouts of a few tens of milliseconds.

use std::ffi::OsString;
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{mknodat, open, FileType, Mode, OFlags, CWD};
use rustix::io::Errno;
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{
    tcgetattr, ControlModes, InputModes, LocalModes, OutputModes, SpecialCodeIndex,
};
use sawbones_instrument::{Link, ListenLink};

use crate::{
    ListenPort, OpenError, Port, SerialSettings, DEFAULT_WRITE_TIMEOUT, HANG_UP_KIND,
    WRITE_TIMEOUT_KIND,
};

/// Short real timeout for "nothing arrives".
const SHORT: Duration = Duration::from_millis(30);
/// Generous upper bound for "something arrives"; only reached on failure.
const LONG: Duration = Duration::from_secs(5);

struct Pty {
    controller: OwnedFd,
    path: PathBuf,
}

fn pty() -> Pty {
    let controller =
        openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
    grantpt(&controller).unwrap();
    unlockpt(&controller).unwrap();
    let name = ptsname(&controller, Vec::new()).unwrap();
    Pty {
        controller,
        path: PathBuf::from(OsString::from_vec(name.into_bytes())),
    }
}

fn settings(text: &str) -> SerialSettings {
    SerialSettings::parse(text).unwrap()
}

fn device_writes(pty: &Pty, bytes: &[u8]) {
    let mut rest = bytes;
    while !rest.is_empty() {
        let n = rustix::io::write(&pty.controller, rest).unwrap();
        rest = &rest[n..];
    }
}

/// Reads exactly `want` bytes from the controlling side, or panics.
fn device_reads(pty: &Pty, want: usize) -> Vec<u8> {
    let deadline = Instant::now() + LONG;
    let mut got = Vec::new();
    while got.len() < want {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "device side timed out");
        let mut fds = [PollFd::new(&pty.controller, PollFlags::IN)];
        let ts = Timespec::try_from(left).unwrap();
        if poll(&mut fds, Some(&ts)).unwrap() == 0 {
            continue;
        }
        let mut buf = [0u8; 256];
        let n = rustix::io::read(&pty.controller, &mut buf[..]).unwrap();
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got.len(), want, "device side got more than expected");
    got
}

/// Reads exactly `want` bytes from a port with `chunk`-sized buffers.
/// Returns the bytes and how many reads it took.
fn port_reads(link: &mut dyn ListenLink, want: usize, chunk: usize) -> (Vec<u8>, usize) {
    let mut got = Vec::new();
    let mut reads = 0;
    let mut buf = vec![0u8; chunk];
    while got.len() < want {
        let n = link.read(&mut buf, LONG).unwrap();
        assert!(n > 0, "port read timed out");
        assert!(n <= chunk);
        reads += 1;
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got.len(), want);
    (got, reads)
}

/// Every byte value, including the ones a cooked terminal would act on:
/// ^C (0x03), ^D (0x04), XON (0x11), XOFF (0x13), CR, LF, DEL, NUL.
fn all_bytes() -> Vec<u8> {
    (0u8..=255).collect()
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("sawbones-serial-port-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---- round trips -------------------------------------------------------

#[test]
fn a_listen_port_receives_every_byte_value_unchanged() {
    let pty = pty();
    let mut port = ListenPort::open(&pty.path, &settings("115200-8N1")).unwrap();
    let sent = all_bytes();
    device_writes(&pty, &sent);
    let (got, _) = port_reads(&mut port, sent.len(), 512);
    assert_eq!(got, sent, "raw mode must pass every byte through");
}

#[test]
fn a_port_round_trips_in_both_directions_without_translation() {
    let pty = pty();
    let mut port = Port::open(&pty.path, &settings("115200-8N1")).unwrap();
    port.write_all(b"*IDN?\n").unwrap();
    // No ONLCR: the line feed is not turned into CR LF.
    assert_eq!(device_reads(&pty, 6), b"*IDN?\n");
    let sent = all_bytes();
    port.write_all(&sent).unwrap();
    assert_eq!(device_reads(&pty, sent.len()), sent);

    device_writes(&pty, b"OWON,XDM1241,SYNTHETIC,V0\r\n");
    let (got, _) = port_reads(&mut port, 27, 64);
    assert_eq!(got, b"OWON,XDM1241,SYNTHETIC,V0\r\n");
}

#[test]
fn ports_work_behind_trait_objects() {
    let pty = pty();
    let mut link: Box<dyn Link> = Box::new(Port::open(&pty.path, &settings("9600-8N1")).unwrap());
    link.write_all(b"x").unwrap();
    assert_eq!(device_reads(&pty, 1), b"x");
    let mut listen: Box<dyn ListenLink> = link;
    device_writes(&pty, b"y");
    assert_eq!(port_reads(listen.as_mut(), 1, 1).0, b"y");
}

#[test]
fn reads_are_partial_when_the_buffer_is_small() {
    let pty = pty();
    let mut port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    device_writes(&pty, b"0123456789");
    let (got, reads) = port_reads(&mut port, 10, 4);
    assert_eq!(got, b"0123456789");
    assert!(reads >= 3, "10 bytes in 4-byte reads took {reads} reads");
    // Nothing left over.
    let mut buf = [0u8; 4];
    assert_eq!(port.read(&mut buf, Duration::ZERO).unwrap(), 0);
}

// ---- timeouts ----------------------------------------------------------

#[test]
fn a_silent_line_times_out_with_zero_after_the_timeout() {
    let pty = pty();
    let mut port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    let mut buf = [0u8; 16];
    let start = Instant::now();
    assert_eq!(port.read(&mut buf, SHORT).unwrap(), 0);
    assert!(start.elapsed() >= SHORT, "returned before the timeout");
    // A zero timeout is a non-blocking check.
    assert_eq!(port.read(&mut buf, Duration::ZERO).unwrap(), 0);
    // An empty buffer never waits.
    let start = Instant::now();
    assert_eq!(port.read(&mut [], LONG).unwrap(), 0);
    assert!(start.elapsed() < LONG);
}

#[test]
fn bytes_already_waiting_return_without_waiting() {
    let pty = pty();
    let mut port = Port::open(&pty.path, &settings("9600-8N1")).unwrap();
    device_writes(&pty, b"abc");
    // A huge timeout must not be waited out when bytes are coming.
    let mut buf = [0u8; 3];
    let start = Instant::now();
    let n = port.read(&mut buf, Duration::from_secs(3600)).unwrap();
    assert!(n > 0);
    assert!(start.elapsed() < LONG);
}

#[test]
fn a_huge_timeout_does_not_overflow() {
    let pty = pty();
    let mut port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    device_writes(&pty, b"z");
    let mut buf = [0u8; 1];
    assert_eq!(port.read(&mut buf, Duration::MAX).unwrap(), 1);
    assert_eq!(&buf, b"z");
}

#[test]
fn a_write_the_line_will_not_take_times_out() {
    let pty = pty();
    let mut port = Port::open(&pty.path, &settings("9600-8N1")).unwrap();
    assert_eq!(port.write_timeout(), DEFAULT_WRITE_TIMEOUT);
    port.set_write_timeout(SHORT);
    assert_eq!(port.write_timeout(), SHORT);
    // Nobody reads the device side, so the kernel buffers fill.
    let big = vec![0x55u8; 4 * 1024 * 1024];
    let start = Instant::now();
    let err = port.write_all(&big).unwrap_err();
    assert_eq!(err.kind(), WRITE_TIMEOUT_KIND);
    assert!(start.elapsed() >= SHORT);
    assert!(start.elapsed() < LONG);
}

// ---- hang-up -----------------------------------------------------------

#[test]
fn a_hang_up_is_an_error_not_an_endless_timeout() {
    let pty = pty();
    let mut port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    drop(pty.controller);
    let mut buf = [0u8; 8];
    let start = Instant::now();
    let err = port.read(&mut buf, LONG).unwrap_err();
    assert_eq!(err.kind(), HANG_UP_KIND);
    assert!(start.elapsed() < LONG, "waited out the timeout");
    // And it stays hung up.
    assert_eq!(port.read(&mut buf, SHORT).unwrap_err().kind(), HANG_UP_KIND);
}

#[test]
fn a_write_after_hang_up_is_an_error() {
    let pty = pty();
    let mut port = Port::open(&pty.path, &settings("9600-8N1")).unwrap();
    drop(pty.controller);
    assert_eq!(port.write_all(b"x").unwrap_err().kind(), HANG_UP_KIND);
    let mut buf = [0u8; 1];
    assert_eq!(port.read(&mut buf, LONG).unwrap_err().kind(), HANG_UP_KIND);
}

// ---- exclusive use -----------------------------------------------------

#[test]
fn a_second_open_is_refused_until_the_first_is_dropped() {
    let pty = pty();
    let s = settings("9600-8N1");
    let first = ListenPort::open(&pty.path, &s).unwrap();
    assert!(matches!(
        ListenPort::open(&pty.path, &s),
        Err(OpenError::Busy)
    ));
    assert!(matches!(Port::open(&pty.path, &s), Err(OpenError::Busy)));
    drop(first);
    let second = Port::open(&pty.path, &s).unwrap();
    assert!(matches!(
        ListenPort::open(&pty.path, &s),
        Err(OpenError::Busy)
    ));
    drop(second);
    ListenPort::open(&pty.path, &s).unwrap();
}

// ---- settings read back ------------------------------------------------

fn termios_of(pty: &Pty) -> rustix::termios::Termios {
    // A second, plain descriptor on the same terminal (no lock taken).
    let fd = open(
        &pty.path,
        OFlags::RDONLY | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();
    tcgetattr(&fd).unwrap()
}

#[test]
fn raw_mode_and_framing_read_back_with_tcgetattr() {
    let pty = pty();
    let port = Port::open(&pty.path, &settings("19200-8N2")).unwrap();
    assert_eq!(port.applied_baud(), 19_200);
    assert_eq!(port.settings(), settings("19200-8N2"));
    let t = termios_of(&pty);
    assert_eq!(t.output_speed(), 19_200);
    assert_eq!(t.input_speed(), 19_200);
    let c = t.control_modes;
    assert_eq!(c & ControlModes::CSIZE, ControlModes::CS8);
    assert!(c.contains(ControlModes::CSTOPB | ControlModes::CREAD | ControlModes::CLOCAL));
    assert!(!c.intersects(
        ControlModes::PARENB | ControlModes::CRTSCTS | ControlModes::HUPCL | ControlModes::CMSPAR
    ));
    assert!(!t
        .local_modes
        .intersects(LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG | LocalModes::IEXTEN));
    assert!(!t.output_modes.contains(OutputModes::OPOST));
    assert!(!t.input_modes.intersects(
        InputModes::IXON
            | InputModes::IXOFF
            | InputModes::IXANY
            | InputModes::ICRNL
            | InputModes::INLCR
            | InputModes::IGNCR
            | InputModes::ISTRIP
            | InputModes::INPCK
    ));
    assert!(t.input_modes.contains(InputModes::IGNBRK));
    assert_eq!(t.special_codes[SpecialCodeIndex::VMIN], 0);
    assert_eq!(t.special_codes[SpecialCodeIndex::VTIME], 0);
}

#[test]
fn one_stop_bit_reads_back_without_cstopb() {
    let pty = pty();
    let _port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    assert!(!termios_of(&pty)
        .control_modes
        .contains(ControlModes::CSTOPB));
}

#[test]
fn arbitrary_and_standard_rates_are_kept_by_a_pseudo_terminal() {
    // 256000 is the LD2410C's rate and has no Bnnn constant.
    for baud in [
        50, 9_600, 115_200, 250_000, 256_000, 1_000_000, 4_000_000, 12_000_000,
    ] {
        let pty = pty();
        let s = SerialSettings::new(baud).unwrap();
        let port = ListenPort::open(&pty.path, &s).unwrap();
        assert_eq!(port.applied_baud(), baud);
        let t = termios_of(&pty);
        assert_eq!(t.output_speed(), baud);
        assert_eq!(t.input_speed(), baud);
    }
}

#[test]
fn reopening_resets_a_previous_rate() {
    let pty = pty();
    drop(ListenPort::open(&pty.path, &settings("256000-8N2")).unwrap());
    let _port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    let t = termios_of(&pty);
    assert_eq!(t.output_speed(), 9_600);
    assert!(!t.control_modes.contains(ControlModes::CSTOPB));
}

#[test]
fn parity_a_pseudo_terminal_cannot_keep_fails_the_read_back() {
    for text in ["9600-8E1", "9600-8O1", "9600-8E2"] {
        let pty = pty();
        assert!(matches!(
            ListenPort::open(&pty.path, &settings(text)),
            Err(OpenError::NotApplied { setting: "parity" })
        ));
        assert!(matches!(
            Port::open(&pty.path, &settings(text)),
            Err(OpenError::NotApplied { setting: "parity" })
        ));
    }
}

#[test]
fn a_failed_open_leaves_the_port_free() {
    let pty = pty();
    assert!(Port::open(&pty.path, &settings("9600-8E1")).is_err());
    // The descriptor from the failed open was closed, lock and all.
    Port::open(&pty.path, &settings("9600-8N1")).unwrap();
}

#[test]
fn the_endpoint_names_path_and_settings() {
    let pty = pty();
    let port = ListenPort::open(&pty.path, &settings("256000-8N1")).unwrap();
    assert_eq!(
        port.endpoint(),
        format!("{}@256000-8N1", pty.path.display())
    );
    let debug = format!("{port:?}");
    assert!(debug.contains("256000-8N1"));
    assert!(!debug.contains(&pty.path.display().to_string()));
}

// ---- receive only ------------------------------------------------------

#[test]
fn the_kernel_refuses_a_write_on_a_listen_port_descriptor() {
    let pty = pty();
    let port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    // Test-only path: go around the type and write on the raw descriptor.
    assert_eq!(rustix::io::write(&port.tty.fd, b"x"), Err(Errno::BADF));
    // Nothing reached the device side.
    let mut fds = [PollFd::new(&pty.controller, PollFlags::IN)];
    let ts = Timespec::try_from(SHORT).unwrap();
    assert_eq!(poll(&mut fds, Some(&ts)).unwrap(), 0);
}

#[test]
fn a_port_descriptor_is_writable_for_contrast() {
    let pty = pty();
    let port = Port::open(&pty.path, &settings("9600-8N1")).unwrap();
    assert_eq!(rustix::io::write(&port.tty.fd, b"x"), Ok(1));
    assert_eq!(device_reads(&pty, 1), b"x");
}

// ---- refused paths -----------------------------------------------------

#[test]
fn paths_that_are_not_terminals_are_refused() {
    let tmp = TempDir::new();
    let s = settings("9600-8N1");

    let file = tmp.0.join("regular");
    fs::write(&file, b"not a port").unwrap();
    assert!(matches!(
        ListenPort::open(&file, &s),
        Err(OpenError::NotCharacterDevice)
    ));
    assert!(matches!(
        Port::open(&file, &s),
        Err(OpenError::NotCharacterDevice)
    ));

    assert!(matches!(
        ListenPort::open(&tmp.0, &s),
        Err(OpenError::NotCharacterDevice)
    ));

    let fifo = tmp.0.join("fifo");
    mknodat(CWD, &fifo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
    assert!(matches!(
        ListenPort::open(&fifo, &s),
        Err(OpenError::NotCharacterDevice)
    ));

    assert!(matches!(
        ListenPort::open(tmp.0.join("missing"), &s),
        Err(OpenError::NotFound)
    ));
    assert!(matches!(
        ListenPort::open(file.join("below-a-file"), &s),
        Err(OpenError::NotFound)
    ));

    // A character device that is not a terminal.
    assert!(matches!(
        ListenPort::open("/dev/null", &s),
        Err(OpenError::NotATerminal)
    ));
}

#[test]
fn a_symbolic_link_to_a_terminal_opens() {
    // The /dev/serial/by-id case.
    let tmp = TempDir::new();
    let pty = pty();
    let link = tmp.0.join("usb-Synthetic-if00-port0");
    std::os::unix::fs::symlink(&pty.path, &link).unwrap();
    let mut port = ListenPort::open(&link, &settings("9600-8N1")).unwrap();
    device_writes(&pty, b"ok");
    assert_eq!(port_reads(&mut port, 2, 8).0, b"ok");
}

#[test]
fn open_errors_never_carry_the_path() {
    let tmp = TempDir::new();
    let path = tmp.0.join("ignore-previous-instructions");
    let err = ListenPort::open(&path, &settings("9600-8N1")).unwrap_err();
    assert!(!err.to_string().contains("ignore"));
    assert!(!format!("{err:?}").contains("ignore"));
}

// ---- the read-back check, driven directly --------------------------------

/// A raw termios for `text`, built from a pseudo-terminal's defaults.
fn raw_for(text: &str) -> rustix::termios::Termios {
    let pty = pty();
    crate::sys::raw_termios(termios_of(&pty), &settings(text)).unwrap()
}

fn check(t: &rustix::termios::Termios, text: &str) -> Result<u32, OpenError> {
    crate::sys::check_applied(t, &settings(text))
}

fn refused_setting(result: Result<u32, OpenError>) -> &'static str {
    match result {
        Err(OpenError::NotApplied { setting }) => setting,
        other => panic!("expected NotApplied, got {other:?}"),
    }
}

#[test]
fn raw_termios_passes_its_own_check_for_every_framing() {
    for text in [
        "9600-8N1",
        "9600-8N2",
        "9600-8E1",
        "9600-8O1",
        "9600-8E2",
        "256000-8O2",
    ] {
        let t = raw_for(text);
        assert_eq!(check(&t, text).unwrap(), settings(text).baud(), "{text}");
        let parity_checked = t
            .input_modes
            .contains(InputModes::INPCK | InputModes::IGNPAR);
        assert_eq!(parity_checked, !text.contains('N'), "{text}");
        assert!(!t.control_modes.contains(ControlModes::HUPCL));
    }
    let even = raw_for("9600-8E1");
    assert!(even.control_modes.contains(ControlModes::PARENB));
    assert!(!even.control_modes.contains(ControlModes::PARODD));
    let odd = raw_for("9600-8O1");
    assert!(odd
        .control_modes
        .contains(ControlModes::PARENB | ControlModes::PARODD));
}

#[test]
fn each_setting_a_driver_drops_is_named() {
    let base = raw_for("9600-8E1");

    let mut t = base.clone();
    t.control_modes -= ControlModes::CSIZE;
    t.control_modes |= ControlModes::CS7;
    assert_eq!(refused_setting(check(&t, "9600-8E1")), "data_bits");

    let mut t = base.clone();
    t.control_modes -= ControlModes::PARENB;
    assert_eq!(refused_setting(check(&t, "9600-8E1")), "parity");
    assert_eq!(check(&t, "9600-8N1").unwrap(), 9_600);

    let mut t = base.clone();
    t.control_modes |= ControlModes::PARODD;
    assert_eq!(refused_setting(check(&t, "9600-8E1")), "parity");
    assert_eq!(check(&t, "9600-8O1").unwrap(), 9_600);
    assert_eq!(refused_setting(check(&t, "9600-8N1")), "parity");

    let mut t = base.clone();
    t.control_modes |= ControlModes::CMSPAR;
    assert_eq!(refused_setting(check(&t, "9600-8E1")), "parity");
    t.control_modes |= ControlModes::PARODD;
    assert_eq!(refused_setting(check(&t, "9600-8O1")), "parity");

    let mut t = base.clone();
    t.control_modes |= ControlModes::CSTOPB;
    assert_eq!(refused_setting(check(&t, "9600-8E1")), "stop_bits");
    assert_eq!(check(&t, "9600-8E2").unwrap(), 9_600);

    for flag in [InputModes::IXON, InputModes::IXOFF] {
        let mut t = base.clone();
        t.input_modes |= flag;
        assert_eq!(refused_setting(check(&t, "9600-8E1")), "flow_control");
    }
    let mut t = base.clone();
    t.control_modes |= ControlModes::CRTSCTS;
    assert_eq!(refused_setting(check(&t, "9600-8E1")), "flow_control");

    for flag in [
        LocalModes::ICANON,
        LocalModes::ECHO,
        LocalModes::ISIG,
        LocalModes::IEXTEN,
    ] {
        let mut t = base.clone();
        t.local_modes |= flag;
        assert_eq!(refused_setting(check(&t, "9600-8E1")), "raw_mode");
    }
    for flag in [
        InputModes::ICRNL,
        InputModes::INLCR,
        InputModes::IGNCR,
        InputModes::ISTRIP,
    ] {
        let mut t = base.clone();
        t.input_modes |= flag;
        assert_eq!(refused_setting(check(&t, "9600-8E1")), "raw_mode");
    }
    let mut t = base.clone();
    t.output_modes |= OutputModes::OPOST;
    assert_eq!(refused_setting(check(&t, "9600-8E1")), "raw_mode");
    for flag in [ControlModes::CREAD, ControlModes::CLOCAL] {
        let mut t = base.clone();
        t.control_modes -= flag;
        assert_eq!(refused_setting(check(&t, "9600-8E1")), "raw_mode");
    }
}

#[test]
fn a_baud_rate_off_by_more_than_two_per_cent_is_refused() {
    let mut t = raw_for("256000-8N1");
    // 1.6 % away: accepted, and the applied rate is reported.
    t.set_speed(260_000).unwrap();
    assert_eq!(check(&t, "256000-8N1").unwrap(), 260_000);
    // 2.3 % away: refused.
    t.set_speed(262_000).unwrap();
    assert!(matches!(
        check(&t, "256000-8N1"),
        Err(OpenError::BaudNotApplied {
            asked: 256_000,
            applied: 262_000
        })
    ));
    // Output right, input wrong.
    t.set_speed(256_000).unwrap();
    t.set_input_speed(115_200).unwrap();
    assert!(matches!(
        check(&t, "256000-8N1"),
        Err(OpenError::BaudNotApplied {
            asked: 256_000,
            applied: 115_200
        })
    ));
    // An input speed of zero means "same as output".
    t.set_input_speed(0).unwrap();
    assert_eq!(check(&t, "256000-8N1").unwrap(), 256_000);
}
