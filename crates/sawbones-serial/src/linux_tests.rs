//! Linux tests against pseudo-terminal pairs. The port under test opens the
//! subsidiary side (`/dev/pts/N`); the test plays the device on the
//! controlling side. No real devices, no network, no sleeps; the only real
//! waits are timeouts of a few tens of milliseconds.

use std::ffi::OsString;
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{mknodat, open, stat, FileType, Mode, OFlags, CWD};
use rustix::io::Errno;
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{
    ioctl_tiocexcl, ioctl_tiocnxcl, tcflow, tcgetattr, tcsetattr, Action, ControlModes, InputModes,
    LocalModes, OptionalActions, OutputModes, SpecialCodeIndex,
};
use sawbones_instrument::{Link, ListenLink};
use sawbones_reading::{Ident, WorldText};

use crate::sys::{proc_holder, same_node, Probe, Tty, MARKS_CLEARED, OPENED_AS_MAX_BYTES};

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
    // Read through the controller end. On Linux that returns the terminal
    // side's settings, and it needs no second open of a port that is held
    // exclusive, which only root would be allowed (#322).
    tcgetattr(&pty.controller).unwrap()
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
fn regression_322_a_failed_open_leaves_the_port_free() {
    let pty = pty();
    assert!(Port::open(&pty.path, &settings("9600-8E1")).is_err());
    // The descriptor from the failed open was closed, lock and all.
    Port::open(&pty.path, &settings("9600-8N1")).unwrap();
}

#[test]
fn the_endpoint_names_device_and_settings() {
    let pty = pty();
    let port = ListenPort::open(&pty.path, &settings("256000-8N1")).unwrap();
    assert_eq!(
        port.endpoint(),
        format!("{}@256000-8N1", pty.path.display())
    );
    assert_eq!(port.device(), pty.path.display().to_string());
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

    // A character device that is not a terminal. Other processes usually
    // hold /dev/null, so the holder check may refuse it first, before it is
    // opened at all.
    assert!(matches!(
        ListenPort::open("/dev/null", &s),
        Err(OpenError::NotATerminal | OpenError::Busy)
    ));
    assert!(matches!(
        Tty::open_with(std::path::Path::new("/dev/null"), &s, false, &mut |_| false),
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

// ---- review findings (#323) --------------------------------------------

/// Opens the subsidiary side the way another program would: no lock, no
/// exclusive mark.
fn other_program_opens(pty: &Pty) -> OwnedFd {
    open(
        &pty.path,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap()
}

#[test]
fn regression_323_a_port_held_without_a_lock_is_refused_untouched() {
    let pty = pty();
    let holder = other_program_opens(&pty);
    // The other program's own settings and its unread input.
    let mut theirs = tcgetattr(&holder).unwrap();
    theirs.set_speed(4_800).unwrap();
    tcsetattr(&holder, OptionalActions::Now, &theirs).unwrap();
    // The other program's terminal is still cooked, so a line.
    device_writes(&pty, b"unread\n");

    for result in [
        ListenPort::open(&pty.path, &settings("115200-8N1")).map(drop),
        Port::open(&pty.path, &settings("115200-8N1")).map(drop),
    ] {
        assert!(matches!(result, Err(OpenError::Busy)), "{result:?}");
    }
    // Not reconfigured, not flushed.
    assert_eq!(termios_of(&pty).output_speed(), 4_800);
    let mut fds = [PollFd::new(&holder, PollFlags::IN)];
    let ts = Timespec::try_from(LONG).unwrap();
    assert_eq!(poll(&mut fds, Some(&ts)).unwrap(), 1);
    let mut buf = [0u8; 16];
    let n = rustix::io::read(&holder, &mut buf[..]).unwrap();
    assert_eq!(&buf[..n], b"unread\n");

    // Once the other program lets go, the port opens.
    drop(holder);
    ListenPort::open(&pty.path, &settings("115200-8N1")).unwrap();
}

/// A made-up `/proc`: `<root>/<pid>/fd/<n>` symbolic links.
fn fake_fd(root: &std::path::Path, pid: &str, fd: &str, target: &std::path::Path) {
    let dir = root.join(pid).join("fd");
    fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(target, dir.join(fd)).unwrap();
}

fn open_in_proc(root: &std::path::Path, pty: &Pty) -> Result<Tty, OpenError> {
    Tty::open_with(&pty.path, &settings("9600-8N1"), false, &mut |probe| {
        proc_holder(root, probe)
    })
}

#[test]
fn regression_323_holders_are_found_in_a_process_tree() {
    let tmp = TempDir::new();
    let root = tmp.0.join("proc");
    let pty = pty();
    let other = self::pty();

    // Things the scan must skip without error.
    fs::create_dir_all(root.join("self").join("fd")).unwrap();
    fake_fd(&root, "self", "3", &pty.path); // not a process number
    fake_fd(&root, "12", "notanumber", &pty.path); // not a descriptor number
    fs::create_dir_all(root.join("13")).unwrap(); // no fd directory
    fs::write(root.join("14"), b"").unwrap(); // a file, not a directory
    fake_fd(
        &root,
        "15",
        "3",
        std::path::Path::new("/dev/sawbones-missing"),
    );
    fake_fd(&root, "15", "4", std::path::Path::new("/dev/null"));
    fake_fd(&root, "15", "5", &other.path);
    fake_fd(&root, "15", "6", std::path::Path::new("pipe:[1234]"));
    let tty = open_in_proc(&root, &pty).unwrap();
    drop(tty);

    // A descriptor naming the device.
    fake_fd(&root, "16", "9", &pty.path);
    assert!(matches!(open_in_proc(&root, &pty), Err(OpenError::Busy)));

    // A missing process tree finds nothing (best effort).
    let tty = open_in_proc(&tmp.0.join("missing"), &pty).unwrap();
    drop(tty);
}

#[test]
fn regression_323_a_holder_under_another_name_is_found_by_device_number() {
    let tmp = TempDir::new();
    let root = tmp.0.join("proc");
    let pty = pty();
    let alias = tmp.0.join("alias");
    std::os::unix::fs::symlink(&pty.path, &alias).unwrap();
    // Link text under /dev/ that is not the device path but leads to it.
    let mut text = PathBuf::from("/dev/..");
    text.push(alias.strip_prefix("/").unwrap());
    fake_fd(&root, "21", "4", &text);
    assert!(matches!(open_in_proc(&root, &pty), Err(OpenError::Busy)));

    // The same trick outside /dev/ is not followed.
    let root2 = tmp.0.join("proc2");
    fake_fd(&root2, "21", "4", &alias);
    drop(open_in_proc(&root2, &pty).unwrap());
}

#[test]
fn regression_323_our_own_descriptor_is_not_a_holder() {
    let pty = pty();
    let node = stat(&pty.path).unwrap();
    let port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    let me = std::process::id();
    let ours = std::os::fd::AsRawFd::as_raw_fd(&port.tty.fd);
    let probe = |ours| Probe {
        device: &pty.path,
        node: &node,
        ours,
    };
    assert!(proc_holder(std::path::Path::new("/proc"), &probe(None)));
    assert!(!proc_holder(
        std::path::Path::new("/proc"),
        &probe(Some((me, ours)))
    ));
    // Another process number with the same descriptor number is not us.
    let tmp = TempDir::new();
    fake_fd(&tmp.0, &(me + 1).to_string(), &ours.to_string(), &pty.path);
    assert!(proc_holder(&tmp.0, &probe(Some((me, ours)))));
}

#[test]
fn regression_323_a_mark_set_by_another_holder_is_not_cleared() {
    let pty = pty();
    let holder = other_program_opens(&pty);
    ioctl_tiocexcl(&holder).unwrap();
    MARKS_CLEARED.with(|n| n.set(0));
    // The first look misses the holder, the second sees it: the race the
    // second look is for.
    let mut looks = 0;
    let result = Tty::open_with(&pty.path, &settings("9600-8N1"), false, &mut |_| {
        looks += 1;
        looks > 1
    });
    // As root the open gets through TIOCEXCL and the second look refuses
    // it; otherwise the kernel refuses the open. Either way it is Busy and
    // the holder's mark stays.
    assert!(matches!(result, Err(OpenError::Busy)), "{result:?}");
    assert!(looks == 1 || looks == 2);
    assert_eq!(MARKS_CLEARED.with(|n| n.get()), 0);
    // The holder clears its own mark (the terminal outlives its close here,
    // because the device side is still open).
    ioctl_tiocnxcl(&holder).unwrap();
    drop(holder);

    // For contrast: a mark this open set is cleared on drop, once.
    let port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    assert_eq!(MARKS_CLEARED.with(|n| n.get()), 0);
    drop(port);
    assert_eq!(MARKS_CLEARED.with(|n| n.get()), 1);
    // And a failed open after the mark was ours clears it too (#322).
    assert!(Port::open(&pty.path, &settings("9600-8E1")).is_err());
    assert_eq!(MARKS_CLEARED.with(|n| n.get()), 2);
    // A holder found before opening: nothing set, nothing cleared.
    let holder = other_program_opens(&pty);
    assert!(matches!(
        ListenPort::open(&pty.path, &settings("9600-8N1")),
        Err(OpenError::Busy)
    ));
    assert_eq!(MARKS_CLEARED.with(|n| n.get()), 2);
    drop(holder);
}

#[test]
fn regression_323_the_opened_node_must_be_the_checked_one() {
    let a = pty();
    let b = pty();
    let sa = stat(&a.path).unwrap();
    let sb = stat(&b.path).unwrap();
    assert!(same_node(&sa, &stat(&a.path).unwrap()));
    assert!(!same_node(&sa, &sb), "two terminals are two nodes");
    let null = stat("/dev/null").unwrap();
    assert!(!same_node(&sa, &null));
    // Same device number on another node (a copy made with mknod) is not
    // the same node either.
    let mut copy = sa;
    copy.st_ino = sa.st_ino.wrapping_add(1);
    assert!(!same_node(&sa, &copy));
    let mut copy = sa;
    copy.st_dev = sa.st_dev.wrapping_add(1);
    assert!(!same_node(&sa, &copy));
    let mut copy = sa;
    copy.st_rdev = sa.st_rdev.wrapping_add(1);
    assert!(!same_node(&sa, &copy));
    // A non-device with matching numbers is refused.
    let tmp = TempDir::new();
    let file = tmp.0.join("f");
    fs::write(&file, b"").unwrap();
    let f = stat(&file).unwrap();
    assert!(!same_node(&f, &f));
    assert_eq!(
        OpenError::DeviceChanged.to_string(),
        "the device changed between the check and the open"
    );
}

#[test]
fn regression_323_endpoint_uses_the_resolved_device_not_the_by_id_name() {
    let tmp = TempDir::new();
    let pty = pty();
    let link = tmp.0.join("usb-Synthetic_Adapter_SERIAL0123-if00-port0");
    std::os::unix::fs::symlink(&pty.path, &link).unwrap();
    // Two hops, like /dev/serial/by-id/x -> ../../ttyUSB0.
    let link2 = tmp.0.join("second-hop");
    std::os::unix::fs::symlink(&link, &link2).unwrap();
    for path in [&link, &link2] {
        let port = Port::open(path, &settings("9600-8N1")).unwrap();
        assert_eq!(port.endpoint(), format!("{}@9600-8N1", pty.path.display()));
        assert!(!port.endpoint().contains("SERIAL0123"));
        assert_eq!(port.device(), pty.path.display().to_string());
        assert_eq!(
            port.opened_as(),
            &WorldText::new(&path.display().to_string(), OPENED_AS_MAX_BYTES)
        );
        assert!(!format!("{port:?}").contains("SERIAL0123"));
    }

    // The host's label replaces the device name in the endpoint.
    let label = Ident::new("/dev/sawbones/meter").unwrap();
    let port = ListenPort::open(&link, &settings("256000-8N1"))
        .unwrap()
        .with_label(&label);
    assert_eq!(port.endpoint(), "/dev/sawbones/meter@256000-8N1");
    assert_eq!(port.device(), pty.path.display().to_string());
    drop(port);
    let port = Port::open(&link, &settings("9600-8N2"))
        .unwrap()
        .with_label(&label);
    assert_eq!(port.endpoint(), "/dev/sawbones/meter@9600-8N2");
}

#[test]
fn regression_323_opened_as_is_bounded_outside_text() {
    let tmp = TempDir::new();
    let pty = pty();
    // A non-UTF-8 link name with a control character.
    let name = std::ffi::OsStr::from_bytes(b"usb-\xff\x1b[2J-if00");
    let link = tmp.0.join(name);
    std::os::unix::fs::symlink(&pty.path, &link).unwrap();
    let port = ListenPort::open(&link, &settings("9600-8N1")).unwrap();
    assert!(!port.endpoint().contains('\u{1b}'));
    assert_eq!(
        port.opened_as(),
        &WorldText::from_bytes_lossy(link.as_os_str().as_bytes(), OPENED_AS_MAX_BYTES)
    );
    assert!(!port.opened_as().was_truncated());
}

/// Fact the docs rely on (#323): the kernel refuses `write(2)` on a
/// read-only descriptor but not terminal ioctls. So the guard is that the
/// descriptor never leaves the crate, and the wiring.
#[test]
fn the_kernel_allows_terminal_ioctls_on_a_read_only_descriptor() {
    let pty = pty();
    let port = ListenPort::open(&pty.path, &settings("9600-8N1")).unwrap();
    // Test-only path: go around the type.
    tcflow(&port.tty.fd, Action::IOn).unwrap();
    // A START character (^Q by default) reached the device side.
    assert_eq!(device_reads(&pty, 1), [0x11]);
}

#[test]
fn regression_323_listen_port_hands_out_no_descriptor() {
    let port_rs = include_str!("port.rs");
    let body = &port_rs
        [port_rs.find("pub struct ListenPort").unwrap()..port_rs.find("pub struct Port").unwrap()];
    for banned in [
        "AsFd for",
        "AsRawFd for",
        "IntoRawFd for",
        "From<ListenPort>",
        "fn into_",
        "fn as_fd",
        "fn as_raw_fd",
        "fn fd(",
        "pub tty",
        ".tty.fd",
    ] {
        assert!(
            !body.contains(banned),
            "ListenPort must not expose `{banned}`"
        );
        assert!(
            !port_rs.contains(&format!("{banned} ListenPort")),
            "{banned}"
        );
    }
    // The field is crate-private, and so is the descriptor inside it.
    assert!(body.contains("pub(crate) tty: Tty"));
    let linux_rs = include_str!("linux.rs");
    assert!(linux_rs.contains("pub(crate) fd: OwnedFd"));
    assert!(!linux_rs.contains("pub fd"));
    // Nothing in the crate implements a descriptor trait.
    for file in [port_rs, linux_rs, include_str!("lib.rs")] {
        for banned in [
            "impl AsFd",
            "impl AsRawFd",
            "impl IntoRawFd",
            "impl From<ListenPort",
        ] {
            assert!(!file.contains(banned), "{banned}");
        }
    }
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
