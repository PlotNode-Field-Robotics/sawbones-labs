//! The owner's signature on the configuration (design section 3: configuration
//! is the owner's only if the owner signed it; decision 13: one key per kind).
//!
//! The owner signs the canonical text ([`crate::canonical`]) with
//! `ssh-keygen -Y sign -n sawbones-config`; the detached armoured signature
//! sits next to the file as `<config path>.sig`. At start the daemon checks it
//! with `ssh-keygen -Y verify`, run with fixed arguments, no shell, an empty
//! environment, a deadline and the canonical text on standard input. The
//! allowed-signers file is checked first: every line must name the principal
//! `owner`, limit its key to exactly `namespaces="sawbones-config"`, and carry
//! a key, so a key that is also listed for another kind (sending, a root
//! window) makes the whole file refused.
//!
//! Anything that does not verify is [`ConfigSigned::Unsigned`] with a reason
//! word. The daemon still starts, read-only; nothing here ever treats a
//! signature that did not verify as signed. This crate has no send path, so
//! signed or not, no port is sendable.
//!
//! The trust anchor is not in the file it vouches for (#496). The daemon takes
//! the allowed-signers path from its start arguments, and refuses a file, or
//! any directory above it, that is not owned by root or the daemon's own user
//! or is writable by group or others ([`UnsignedReason::AllowedSignersNotOwnerOnly`]).
//!
//! A good signature counts only for this bench and this point in its history
//! (#497): the signed `bench_id` must equal the daemon's `--bench-id`, and the
//! signed `config_serial` must not be lower than the highest one the daemon
//! accepted before, which it keeps in `config.serial` in the state directory.
//! The serial is recorded only when the signature is accepted.
//!
//! The same serial is not a licence to swap texts (#510): when the signed
//! `config_serial` equals the highest accepted, the canonical text must be
//! exactly the one in `config.signed`, else the file is
//! [`UnsignedReason::SerialTextChanged`]. The text is recorded before the
//! serial, so a crash between the two leaves a state the next start accepts.
//!
//! Every file this module reads is opened with `O_NOFOLLOW | O_NONBLOCK` and
//! checked with `fstat` on the open file, so a link, or a FIFO swapped in after
//! an earlier check, is refused without hanging the daemon (#468, #510).
//!
//! The checker copies the allowed-signers file it validated and the signature
//! it read into private files in the state directory and hands `ssh-keygen`
//! those copies, so what was checked is what is used.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The one namespace this key may sign for.
pub const CONFIG_NAMESPACE: &str = "sawbones-config";
/// The one principal accepted.
pub const PRINCIPAL: &str = "owner";
/// Where `ssh-keygen` is, unless a test says otherwise.
pub const DEFAULT_PROGRAM: &str = "/usr/bin/ssh-keygen";
/// How long `ssh-keygen` may run before it is killed.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(5);
/// The file in the state directory that holds the canonical text last
/// accepted as signed.
pub const SIGNED_FILE: &str = "config.signed";
/// The file in the state directory that holds the highest `config_serial`
/// accepted so far, as decimal text.
pub const SERIAL_FILE: &str = "config.serial";
/// The largest allowed-signers file or signature read, in bytes.
pub const MAX_FILE_BYTES: u64 = 16 * 1024;

const SIG_BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";

/// Why the configuration is not signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsignedReason {
    /// The daemon was given no allowed-signers file (or the bench is not the
    /// daemon).
    NoAllowedSigners,
    /// The allowed-signers file, or a directory above it, is not owned by
    /// root or the daemon's own user, or is writable by group or others.
    AllowedSignersNotOwnerOnly,
    /// The allowed-signers file is missing, unreadable, malformed, or lists a
    /// principal other than `owner` or a namespace other than
    /// `sawbones-config` on any line.
    AllowedSignersBad,
    /// There is no signature file next to the configuration.
    NoSignature,
    /// The signature file exists but cannot be read, is too large or is not
    /// an armoured SSH signature.
    SignatureUnreadable,
    /// `ssh-keygen` did not accept the signature: a wrong namespace, a key
    /// not in the allowed-signers file, or a canonical text that changed
    /// after signing.
    BadSignature,
    /// `ssh-keygen` could not be run, or ran out of time.
    VerifierFailed,
    /// `ssh-keygen` said it verified, in words this host does not expect.
    VerifyOutputUnexpected,
    /// The signature verified, but the signed text names no `bench_id`, or the
    /// daemon was started without `--bench-id`.
    NoBenchId,
    /// The signature verified, for another bench's id.
    OtherBench,
    /// The signature verified, but its `config_serial` is lower than the
    /// highest one accepted before: an older signed configuration.
    SerialRolledBack,
    /// The accepted serial in the state directory cannot be read as a number
    /// or cannot be written, so a rollback could not be told apart.
    SerialStateBad,
    /// The signature verified, at the same `config_serial` as the one already
    /// accepted, but over a different canonical text than the one kept in
    /// `config.signed`: two texts signed at one serial (#510). Raise the
    /// serial.
    SerialTextChanged,
}

impl UnsignedReason {
    /// The reason word, in `orient`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            UnsignedReason::NoAllowedSigners => "no_allowed_signers",
            UnsignedReason::AllowedSignersNotOwnerOnly => "allowed_signers_not_owner_only",
            UnsignedReason::AllowedSignersBad => "allowed_signers_bad",
            UnsignedReason::NoSignature => "no_signature",
            UnsignedReason::SignatureUnreadable => "signature_unreadable",
            UnsignedReason::BadSignature => "bad_signature",
            UnsignedReason::VerifierFailed => "verifier_failed",
            UnsignedReason::VerifyOutputUnexpected => "verify_output_unexpected",
            UnsignedReason::NoBenchId => "no_bench_id",
            UnsignedReason::OtherBench => "other_bench",
            UnsignedReason::SerialRolledBack => "serial_rolled_back",
            UnsignedReason::SerialStateBad => "serial_state_bad",
            UnsignedReason::SerialTextChanged => "serial_text_changed",
        }
    }
}

/// Every reason word, for the output schema.
pub const REASON_WORDS: [&str; 13] = [
    "no_allowed_signers",
    "allowed_signers_not_owner_only",
    "allowed_signers_bad",
    "no_signature",
    "signature_unreadable",
    "bad_signature",
    "verifier_failed",
    "verify_output_unexpected",
    "no_bench_id",
    "other_bench",
    "serial_rolled_back",
    "serial_state_bad",
    "serial_text_changed",
];

/// Whether the owner's signature on the configuration verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSigned {
    /// The signature verified under a key listed for `sawbones-config`.
    Signed {
        /// The signer's key fingerprint, `SHA256:` and base64.
        key: String,
    },
    /// It did not, and why.
    Unsigned {
        /// The reason.
        reason: UnsignedReason,
    },
}

impl ConfigSigned {
    /// Unsigned for `reason`.
    #[must_use]
    pub const fn unsigned(reason: UnsignedReason) -> Self {
        ConfigSigned::Unsigned { reason }
    }

    /// Whether the signature verified.
    #[must_use]
    pub const fn is_signed(&self) -> bool {
        matches!(self, ConfigSigned::Signed { .. })
    }
}

/// Checks the text of an allowed-signers file: every non-comment line is
/// `owner namespaces="sawbones-config" <type> <base64> [comment]`, and there
/// is at least one.
///
/// The file must be plain printable ASCII (space to `~`, tab and newline):
/// `ssh-keygen` strips only spaces and tabs before it looks for `#`, so any
/// other byte (a Unicode space, a carriage return) could make a line this
/// check reads as a comment into one `ssh-keygen` reads as a key (#445).
fn allowed_signers_ok(text: &str) -> bool {
    if !text
        .bytes()
        .all(|b| matches!(b, b' '..=b'~' | b'\t' | b'\n'))
    {
        return false;
    }
    let want = format!("namespaces=\"{CONFIG_NAMESPACE}\"");
    let mut keys = 0usize;
    for line in text.split('\n') {
        let line = line.trim_matches(|c| c == ' ' || c == '\t');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split([' ', '\t']).filter(|w| !w.is_empty());
        let (Some(who), Some(option), Some(key_type), Some(b64)) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return false;
        };
        let b64_ok = !b64.is_empty()
            && b64
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
        let type_ok = key_type
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'@' | b'.' | b'_'));
        if who != PRINCIPAL || option != want || !b64_ok || !type_ok {
            return false;
        }
        keys += 1;
    }
    keys > 0
}

/// `O_NOFOLLOW | O_NONBLOCK`.
#[cfg(target_os = "linux")]
const READ_FLAGS: i32 =
    rustix::fs::OFlags::NOFOLLOW.bits() as i32 | rustix::fs::OFlags::NONBLOCK.bits() as i32;
/// `O_NOFOLLOW | O_NONBLOCK` on macOS, where the bench is developed.
#[cfg(target_os = "macos")]
const READ_FLAGS: i32 = 0x100 | 0x4;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const READ_FLAGS: i32 = 0;

/// Opens `path` for reading without following a link at its last component
/// and without blocking on a FIFO, then checks with `fstat` that what is open
/// is a regular file. Safe whatever happened to the path since an earlier
/// check (#468, #510).
fn open_regular(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(READ_FLAGS)
        .open(path)?;
    if file.metadata()?.file_type().is_file() {
        Ok(file)
    } else {
        Err(io::Error::from(io::ErrorKind::InvalidInput))
    }
}

fn read_capped(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    open_regular(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= MAX_FILE_BYTES).then_some(bytes))
}

static NEXT_WORK_FILE: AtomicU64 = AtomicU64::new(0);

/// A private file in the state directory, removed on drop.
struct WorkFile(PathBuf);

impl WorkFile {
    fn create(dir: &Path, suffix: &str, content: &[u8]) -> io::Result<Self> {
        for _ in 0..16 {
            let n = NEXT_WORK_FILE.fetch_add(1, Ordering::SeqCst);
            let path = dir.join(format!("config-verify-{}-{n}.{suffix}", std::process::id()));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(mut f) => {
                    let file = WorkFile(path);
                    f.write_all(content)?;
                    f.sync_data()?;
                    return Ok(file);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists))
    }
}

impl Drop for WorkFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

enum RunError {
    Spawn,
    Timeout,
}

/// Runs `program` with exactly `args`: no shell, an empty environment,
/// working directory `/`, `input` on standard input, at most 4 KiB of
/// standard output kept, killed at `deadline`. Returns the exit code and the
/// standard output.
fn run_fixed(
    program: &Path,
    args: &[OsString],
    input: &[u8],
    deadline: Duration,
) -> Result<(Option<i32>, Vec<u8>), RunError> {
    if !program.is_absolute() {
        return Err(RunError::Spawn);
    }
    let started = Instant::now();
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| RunError::Spawn)?;
    let writer = child.stdin.take().map(|mut stdin| {
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        })
    });
    // The reader hands its bytes over a channel so the deadline also covers
    // reading standard output after `ssh-keygen` has exited (#468).
    let (sender, receiver) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = out.take(4096).read_to_end(&mut kept);
            let _ = sender.send(kept);
        });
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                join_writer(writer);
                return Err(RunError::Spawn);
            }
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            join_writer(writer);
            return Err(RunError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // The child is gone, so its pipe ends are closed and the writer's write
    // has ended (an error on a closed pipe is ignored): joining is safe.
    join_writer(writer);
    let left = deadline.saturating_sub(started.elapsed());
    let Ok(stdout) = receiver.recv_timeout(left) else {
        return Err(RunError::Timeout);
    };
    Ok((status.code(), stdout))
}

fn join_writer(writer: Option<std::thread::JoinHandle<()>>) {
    if let Some(w) = writer {
        let _ = w.join();
    }
}

/// Removes what a crashed check left in the state directory: the private
/// copies `config-verify-<pid>-<n>.*` and the temporary files
/// `config.signed.<pid>.tmp` and `config.serial.<pid>.tmp` of any other
/// process (#468). The daemon holds the state directory's lock, so no other
/// process is writing them. Links and directories are left alone.
fn sweep_stale(state_dir: &Path) {
    let me = std::process::id().to_string();
    let Ok(entries) = fs::read_dir(state_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let pid = if let Some(rest) = name.strip_prefix("config-verify-") {
            rest.split('-').next()
        } else if let Some(rest) = [SIGNED_FILE, SERIAL_FILE]
            .iter()
            .find_map(|f| name.strip_prefix(&format!("{f}.")))
        {
            rest.strip_suffix(".tmp")
        } else {
            None
        };
        let Some(pid) = pid else { continue };
        if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) || pid == me {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The fingerprint in `ssh-keygen`'s success line, if the line is exactly
/// `Good "sawbones-config" signature for owner with <TYPE> key SHA256:<b64>`.
fn good_line_key(stdout: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(stdout).ok()?;
    let line = text.strip_suffix('\n')?;
    if line.contains('\n') {
        return None;
    }
    let prefix = format!("Good \"{CONFIG_NAMESPACE}\" signature for {PRINCIPAL} with ");
    let rest = line.strip_prefix(&prefix)?;
    let mut words = rest.split(' ');
    let (key_type, key_word, fingerprint) = (words.next()?, words.next()?, words.next()?);
    if words.next().is_some() || key_word != "key" || key_type.is_empty() {
        return None;
    }
    let body = fingerprint.strip_prefix("SHA256:")?;
    let ok = !body.is_empty()
        && body.len() <= 64
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'));
    ok.then(|| fingerprint.to_owned())
}

/// Writes `canonical` to `<state_dir>/config.signed` atomically: a temporary
/// file, synced, renamed over the old one, mode 0600.
///
/// # Errors
///
/// The I/O error that stopped it.
pub fn record_signed(state_dir: &Path, canonical: &str) -> io::Result<()> {
    write_private_atomic(state_dir, SIGNED_FILE, canonical.as_bytes())
}

/// Writes `content` to `<state_dir>/<name>` atomically, mode 0600: a
/// temporary file, synced, renamed over the old one, the directory synced.
fn write_private_atomic(state_dir: &Path, name: &str, content: &[u8]) -> io::Result<()> {
    let tmp = state_dir.join(format!("{name}.{}.tmp", std::process::id()));
    let result = write_via(&tmp, state_dir, name, content);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_via(tmp: &Path, state_dir: &Path, name: &str, content: &[u8]) -> io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(tmp)?;
    f.write_all(content)?;
    f.sync_all()?;
    fs::rename(tmp, state_dir.join(name))?;
    fs::File::open(state_dir)?.sync_all()
}

/// The highest `config_serial` accepted so far: 0 when none was recorded;
/// `Err` when the file is there and is not exactly a decimal number.
fn accepted_serial(state_dir: &Path) -> Result<Option<u64>, ()> {
    let mut bytes = Vec::new();
    match open_regular(&state_dir.join(SERIAL_FILE)) {
        Ok(f) => {
            f.take(64).read_to_end(&mut bytes).map_err(|_| ())?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| ())?;
    let digits = text.strip_suffix('\n').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    digits.parse().map(Some).map_err(|_| ())
}

/// The canonical text last accepted as signed: `Ok(None)` when the state
/// directory has none, `Err` when the file is there and cannot be read as
/// text.
fn read_signed(state_dir: &Path) -> Result<Option<String>, ()> {
    let file = match open_regular(&state_dir.join(SIGNED_FILE)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let mut b = Vec::new();
    file.take(crate::config::MAX_CONFIG_BYTES * 8 + 1)
        .read_to_end(&mut b)
        .map_err(|_| ())?;
    if b.len() as u64 > crate::config::MAX_CONFIG_BYTES * 8 {
        return Err(());
    }
    String::from_utf8(b).map(Some).map_err(|_| ())
}

/// The canonical text last accepted as signed, if the state directory has
/// one.
#[must_use]
pub fn last_signed(state_dir: &Path) -> Option<String> {
    read_signed(state_dir).ok().flatten()
}

/// Where the signature for the configuration at `config_path` is:
/// `<config path>.sig`.
#[must_use]
pub fn signature_path(config_path: &Path) -> PathBuf {
    let mut os = config_path.as_os_str().to_owned();
    os.push(".sig");
    PathBuf::from(os)
}

/// What a check is given: the text, where the signature and the trust anchor
/// are, the state directory and the bench binding.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The canonical text that was signed.
    pub canonical: &'a str,
    /// The detached signature file.
    pub sig_path: &'a Path,
    /// The daemon's `--config-allowed-signers`; `None` is unsigned.
    pub allowed_signers: Option<&'a Path>,
    /// The daemon's private state directory.
    pub state_dir: &'a Path,
    /// The `bench_id` in the signed text, if it has one.
    pub signed_bench_id: Option<&'a str>,
    /// The daemon's `--bench-id`, if it was given one.
    pub daemon_bench_id: Option<&'a str>,
    /// The `config_serial` in the signed text.
    pub serial: u64,
}

/// The user ids whose ownership of the allowed-signers file and its
/// directories is trusted: root and the daemon's own effective user.
#[must_use]
pub fn default_trusted_uids() -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        vec![0, rustix::process::geteuid().as_raw()]
    }
    #[cfg(not(target_os = "linux"))]
    {
        vec![0]
    }
}

/// Whether `path` and every directory above it is owned by one of `trusted`,
/// is not writable by group or others, and is not a link. `path` must be
/// absolute and in plain form (no `.` or `..`).
fn owner_only_chain(path: &Path, trusted: &[u32]) -> bool {
    if !path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    {
        return false;
    }
    path.ancestors().all(|p| {
        fs::symlink_metadata(p).is_ok_and(|m| {
            !m.file_type().is_symlink() && trusted.contains(&m.uid()) && m.mode() & 0o022 == 0
        })
    })
}

/// Checks the signature on the text with the real `ssh-keygen`, and on
/// success records the text as `<state_dir>/config.signed` and the serial in
/// `<state_dir>/config.serial`.
#[must_use]
pub fn verify_config(req: &Request) -> ConfigSigned {
    verify_with(
        Path::new(DEFAULT_PROGRAM),
        DEFAULT_DEADLINE,
        &default_trusted_uids(),
        req,
    )
}

/// [`verify_config`] with the program, the deadline and the trusted user ids
/// chosen: the seam for tests, which need a different deadline, a stand-in
/// program or the test user's id. Nothing in the daemon passes anything but
/// the defaults.
#[must_use]
pub fn verify_with(
    program: &Path,
    deadline: Duration,
    trusted_uids: &[u32],
    req: &Request,
) -> ConfigSigned {
    use UnsignedReason as R;
    let Request {
        canonical,
        sig_path,
        allowed_signers,
        state_dir,
        signed_bench_id,
        daemon_bench_id,
        serial,
    } = *req;
    let no = ConfigSigned::unsigned;
    sweep_stale(state_dir);
    let Some(allowed) = allowed_signers else {
        return no(R::NoAllowedSigners);
    };
    // The allowed-signers file: a regular file (not a link), small, and
    // every line limited to this one namespace and principal.
    match fs::symlink_metadata(allowed) {
        Ok(m) if m.file_type().is_file() => {}
        _ => return no(R::AllowedSignersBad),
    }
    // Who may have written it: the file and every directory above it.
    if !owner_only_chain(allowed, trusted_uids) {
        return no(R::AllowedSignersNotOwnerOnly);
    }
    let allowed_bytes = read_capped(allowed);
    let Ok(Some(allowed_bytes)) = allowed_bytes else {
        return no(R::AllowedSignersBad);
    };
    match std::str::from_utf8(&allowed_bytes) {
        Ok(text) if allowed_signers_ok(text) => {}
        _ => return no(R::AllowedSignersBad),
    }
    let sig_bytes = match read_capped(sig_path) {
        Ok(Some(b)) => b,
        Ok(None) => return no(R::SignatureUnreadable),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return no(R::NoSignature),
        Err(_) => return no(R::SignatureUnreadable),
    };
    match std::str::from_utf8(&sig_bytes) {
        Ok(text) if text.trim_start().starts_with(SIG_BEGIN) => {}
        _ => return no(R::SignatureUnreadable),
    }
    let (Ok(allowed_copy), Ok(sig_copy)) = (
        WorkFile::create(state_dir, "allowed", &allowed_bytes),
        WorkFile::create(state_dir, "sig", &sig_bytes),
    ) else {
        return no(R::VerifierFailed);
    };
    let args: Vec<OsString> = vec![
        "-Y".into(),
        "verify".into(),
        "-f".into(),
        allowed_copy.0.clone().into(),
        "-I".into(),
        PRINCIPAL.into(),
        "-n".into(),
        CONFIG_NAMESPACE.into(),
        "-s".into(),
        sig_copy.0.clone().into(),
    ];
    let Ok((status, stdout)) = run_fixed(program, &args, canonical.as_bytes(), deadline) else {
        return no(R::VerifierFailed);
    };
    drop((allowed_copy, sig_copy));
    if status != Some(0) {
        return no(R::BadSignature);
    }
    let Some(key) = good_line_key(&stdout) else {
        return no(R::VerifyOutputUnexpected);
    };
    // Bound to this bench and not older than the last accepted: checked
    // after the signature, and the serial kept only on acceptance.
    let (Some(signed_id), Some(daemon_id)) = (signed_bench_id, daemon_bench_id) else {
        return no(R::NoBenchId);
    };
    if signed_id != daemon_id {
        return no(R::OtherBench);
    }
    let Ok(highest) = accepted_serial(state_dir) else {
        return no(R::SerialStateBad);
    };
    if highest.is_some_and(|h| serial < h) {
        return no(R::SerialRolledBack);
    }
    // The same serial may be signed again only over the same text (#510).
    // `config.signed` is advisory for everything else, but here a missing
    // record is not a licence: it is accepted only when it is not there at
    // all (a first start, or a state directory from before this check).
    let previous = match read_signed(state_dir) {
        Ok(p) => p,
        Err(()) => return no(R::SerialStateBad),
    };
    if highest == Some(serial) && previous.as_deref().is_some_and(|p| p != canonical) {
        return no(R::SerialTextChanged);
    }
    // The text first, then the serial: a crash between the two leaves the
    // new text with the old serial, which the next start accepts. The other
    // order would leave the new serial with the old text, and the owner's own
    // file would then be refused as a swap. A record that cannot be written
    // leaves a later check unable to tell texts apart, so it is a refusal.
    if previous.as_deref() != Some(canonical) && record_signed(state_dir, canonical).is_err() {
        return no(R::SerialStateBad);
    }
    if highest != Some(serial)
        && write_private_atomic(state_dir, SERIAL_FILE, format!("{serial}\n").as_bytes()).is_err()
    {
        return no(R::SerialStateBad);
    }
    ConfigSigned::Signed { key }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    const KEYGEN: &str = DEFAULT_PROGRAM;

    /// Whether `ssh-keygen` is installed. Outside CI a missing one skips the
    /// test with a note; under CI (`CI` set, as on GitHub's runners) it is
    /// an error, so a test cannot pass by skipping there.
    fn have_keygen() -> bool {
        present(Path::new(KEYGEN), std::env::var_os("CI")).unwrap()
    }

    fn present(tool: &Path, ci: Option<OsString>) -> Result<bool, String> {
        match (tool.is_file(), ci) {
            (true, _) => Ok(true),
            (false, Some(_)) => Err(format!("CI is set and {} is not installed", tool.display())),
            (false, None) => {
                eprintln!("skipped: {} is not installed", tool.display());
                Ok(false)
            }
        }
    }

    #[test]
    fn regression_445_a_missing_keygen_fails_under_ci() {
        let missing = Path::new("/nonexistent/sawbones/ssh-keygen");
        assert!(present(missing, Some("true".into())).is_err());
        assert_eq!(present(missing, None), Ok(false));
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let n = NEXT_WORK_FILE.fetch_add(1, Ordering::SeqCst);
            // Not `/tmp`: the allowed-signers file's directories must not be
            // writable by others (#496), and `/tmp` is. The workspace's own
            // `target/` is the user's.
            let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/config-sig-tests");
            fs::create_dir_all(&base).unwrap();
            let base = fs::canonicalize(base).unwrap();
            let p = base.join(format!("{name}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
            Dir(p)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A throwaway ed25519 key in the test's own temporary directory.
    fn throwaway_key(dir: &Path, name: &str) -> (PathBuf, String) {
        let key = dir.join(name);
        let ok = Command::new(KEYGEN)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let public = fs::read_to_string(key.with_extension("pub")).unwrap();
        let mut words = public.split_whitespace();
        let line = format!("{} {}", words.next().unwrap(), words.next().unwrap());
        (key, line)
    }

    /// Signs the file `text` in `dir` with `key` in `namespace` and returns
    /// the armoured signature.
    fn sign(dir: &Path, key: &Path, namespace: &str, text: &str) -> String {
        let file = dir.join("to-sign");
        fs::write(&file, text).unwrap();
        let _ = fs::remove_file(dir.join("to-sign.sig"));
        let ok = Command::new(KEYGEN)
            .args(["-Y", "sign", "-n", namespace, "-f"])
            .arg(key)
            .arg(&file)
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok);
        fs::read_to_string(dir.join("to-sign.sig")).unwrap()
    }

    fn write_private(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    const TEXT: &str =
        "sawbones-config canonical v2\nbench_id bench-1\nconfig_serial 5\nhost poll_ms 1000\n";
    const BENCH: &str = "bench-1";

    struct Setup {
        dir: Dir,
        state: PathBuf,
        key: PathBuf,
        public: String,
        sig_path: PathBuf,
        allowed: PathBuf,
    }

    fn setup(name: &str) -> Setup {
        let dir = Dir::new(name);
        let state = dir.0.join("state");
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let (key, public) = throwaway_key(&dir.0, "k");
        let sig_path = dir.0.join("saw-bench.toml.sig");
        let allowed = dir.0.join("allowed_signers");
        write_private(
            &allowed,
            &format!("owner namespaces=\"{CONFIG_NAMESPACE}\" {public}\n"),
        );
        Setup {
            dir,
            state,
            key,
            public,
            sig_path,
            allowed,
        }
    }

    /// The test user's id: the owner of everything the tests make.
    fn me(s: &Setup) -> u32 {
        fs::metadata(&s.dir.0).unwrap().uid()
    }

    fn request<'a>(s: &'a Setup, text: &'a str, serial: u64) -> Request<'a> {
        Request {
            canonical: text,
            sig_path: &s.sig_path,
            allowed_signers: Some(&s.allowed),
            state_dir: &s.state,
            signed_bench_id: Some(BENCH),
            daemon_bench_id: Some(BENCH),
            serial,
        }
    }

    fn check_with(s: &Setup, text: &str, trusted: &[u32], serial: u64) -> ConfigSigned {
        verify_with(
            Path::new(KEYGEN),
            DEFAULT_DEADLINE,
            trusted,
            &request(s, text, serial),
        )
    }

    fn check(s: &Setup, text: &str) -> ConfigSigned {
        check_with(s, text, &[0, me(s)], 5)
    }

    fn reason(c: &ConfigSigned) -> &'static str {
        match c {
            ConfigSigned::Unsigned { reason } => reason.as_str(),
            ConfigSigned::Signed { .. } => "signed",
        }
    }

    #[test]
    fn regression_445_a_good_signature_verifies_and_is_recorded() {
        if !have_keygen() {
            return;
        }
        let s = setup("good");
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        match check(&s, TEXT) {
            ConfigSigned::Signed { key } => {
                assert!(key.starts_with("SHA256:"), "{key}");
            }
            other => panic!("not signed: {other:?}"),
        }
        assert_eq!(last_signed(&s.state).as_deref(), Some(TEXT));
        let mode = fs::metadata(s.state.join(SIGNED_FILE)).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Only config.signed and config.serial are left in the state
        // directory, both private.
        let mut left: Vec<_> = fs::read_dir(&s.state)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        left.sort();
        let mut want = vec![OsString::from(SIGNED_FILE), OsString::from(SERIAL_FILE)];
        want.sort();
        assert_eq!(left, want);
        assert_eq!(
            fs::read_to_string(s.state.join(SERIAL_FILE)).unwrap(),
            "5\n"
        );
        let mode = fs::metadata(s.state.join(SERIAL_FILE)).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn regression_445_a_signature_in_another_namespace_is_unsigned() {
        if !have_keygen() {
            return;
        }
        let s = setup("ns");
        let sig = sign(&s.dir.0, &s.key, "sawbones-serial-send", TEXT);
        write_private(&s.sig_path, &sig);
        assert_eq!(reason(&check(&s, TEXT)), "bad_signature");
        assert!(last_signed(&s.state).is_none());
    }

    #[test]
    fn regression_445_a_key_listed_for_two_namespaces_refuses_the_file() {
        if !have_keygen() {
            return;
        }
        let s = setup("two");
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        write_private(
            &s.allowed,
            &format!(
                "owner namespaces=\"{CONFIG_NAMESPACE},sawbones-serial-send\" {}\n",
                s.public
            ),
        );
        assert_eq!(reason(&check(&s, TEXT)), "allowed_signers_bad");
        // Another principal, no namespaces option, and an extra line for a
        // second kind each refuse the whole file too.
        for bad in [
            format!("someone namespaces=\"{CONFIG_NAMESPACE}\" {}\n", s.public),
            format!("owner {}\n", s.public),
            format!(
                "owner namespaces=\"{CONFIG_NAMESPACE}\" {p}\nowner namespaces=\"sawbones-serial-send\" {p}\n",
                p = s.public
            ),
            "# only a comment\n".to_owned(),
        ] {
            write_private(&s.allowed, &bad);
            assert_eq!(reason(&check(&s, TEXT)), "allowed_signers_bad", "{bad}");
        }
        assert!(last_signed(&s.state).is_none());
    }

    #[test]
    fn regression_445_a_hidden_line_refuses_the_allowed_signers_file() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA== k";
        let good = format!("owner namespaces=\"{CONFIG_NAMESPACE}\" {key}\n");
        assert!(allowed_signers_ok(&good));
        assert!(allowed_signers_ok(&format!("# c\n\t{good}")));
        // ssh-keygen strips only spaces and tabs before `#`: a line that
        // starts with another space is a key line to it, with principal
        // pattern `\u{2003}#,*` matching `owner` and no namespace limit.
        for hidden in [
            format!("{good}\u{2003}#,* {key}\n"),
            format!("{good}\u{2003}#,* cert-authority {key}\n"),
            format!("{good}\u{a0}# x\n"),
            format!("{good}\r# x\n"),
            format!("{good}\x0b#,* {key}\n"),
            format!("{good}\x0c#,* {key}\n"),
            good.replace('\n', "\r\n"),
        ] {
            assert!(!allowed_signers_ok(&hidden), "{hidden:?}");
        }
    }

    #[test]
    fn regression_445_text_changed_after_signing_is_unsigned() {
        if !have_keygen() {
            return;
        }
        let s = setup("changed");
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        let changed = TEXT.replace("1000", "1001");
        assert_eq!(reason(&check(&s, &changed)), "bad_signature");
    }

    #[test]
    fn regression_445_a_key_not_in_the_allowed_file_is_unsigned() {
        if !have_keygen() {
            return;
        }
        let s = setup("stranger");
        let (other, _) = throwaway_key(&s.dir.0, "other");
        write_private(&s.sig_path, &sign(&s.dir.0, &other, CONFIG_NAMESPACE, TEXT));
        assert_eq!(reason(&check(&s, TEXT)), "bad_signature");
    }

    #[test]
    fn regression_445_missing_and_unreadable_pieces_say_so() {
        if !have_keygen() {
            return;
        }
        let s = setup("pieces");
        // No signature file.
        assert_eq!(reason(&check(&s, TEXT)), "no_signature");
        // A signature file that is not a signature.
        write_private(&s.sig_path, "not a signature\n");
        assert_eq!(reason(&check(&s, TEXT)), "signature_unreadable");
        let trusted = [0, me(&s)];
        let with = |allowed: Option<&Path>| {
            let mut req = request(&s, TEXT, 5);
            req.allowed_signers = allowed;
            verify_with(Path::new(KEYGEN), DEFAULT_DEADLINE, &trusted, &req)
        };
        // No allowed-signers path at all.
        assert_eq!(reason(&with(None)), "no_allowed_signers");
        // An allowed-signers file that is missing, or a link.
        let gone = s.dir.0.join("missing");
        assert_eq!(reason(&with(Some(&gone))), "allowed_signers_bad");
        let link = s.dir.0.join("link");
        std::os::unix::fs::symlink(&s.allowed, &link).unwrap();
        assert_eq!(reason(&with(Some(&link))), "allowed_signers_bad");
    }

    #[test]
    fn regression_445_a_verifier_that_cannot_run_or_hangs_is_unsigned() {
        let dir = Dir::new("verifier");
        let state = dir.0.join("state");
        fs::create_dir(&state).unwrap();
        let sig = dir.0.join("c.sig");
        write_private(
            &sig,
            &format!("{SIG_BEGIN}\nAAAA\n-----END SSH SIGNATURE-----\n"),
        );
        let allowed = dir.0.join("allowed");
        write_private(
            &allowed,
            &format!("owner namespaces=\"{CONFIG_NAMESPACE}\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5\n"),
        );
        let me = fs::metadata(&dir.0).unwrap().uid();
        let run = |program: &Path, deadline: Duration| {
            verify_with(
                program,
                deadline,
                &[0, me],
                &Request {
                    canonical: TEXT,
                    sig_path: &sig,
                    allowed_signers: Some(&allowed),
                    state_dir: &state,
                    signed_bench_id: Some(BENCH),
                    daemon_bench_id: Some(BENCH),
                    serial: 5,
                },
            )
        };
        let missing = Path::new("/nonexistent/sawbones/ssh-keygen");
        assert_eq!(reason(&run(missing, DEFAULT_DEADLINE)), "verifier_failed");
        // A stand-in that never answers is killed at the deadline.
        let hang = dir.0.join("hang.sh");
        fs::write(&hang, "#!/bin/sh\nsleep 30\n").unwrap();
        fs::set_permissions(&hang, fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        assert_eq!(
            reason(&run(&hang, Duration::from_millis(300))),
            "verifier_failed"
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        let sh = Path::new("/bin/sh");
        if sh.is_file() {
            // `sh -Y ...` fails at once (an illegal option).
            assert_eq!(reason(&run(sh, Duration::from_secs(5))), "bad_signature");
        }
        assert!(last_signed(&state).is_none());
    }

    // ---- #496: the trust anchor must be the owner's alone ----------------

    #[test]
    fn regression_496_an_allowed_signers_file_others_could_write_is_refused() {
        if !have_keygen() {
            return;
        }
        let s = setup("owner-only");
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        let me = me(&s);
        // A user who is neither root nor the daemon's: its files do not count.
        assert_eq!(
            reason(&check_with(&s, TEXT, &[], 5)),
            "allowed_signers_not_owner_only"
        );
        assert_eq!(
            reason(&check_with(&s, TEXT, &[me.wrapping_add(1)], 5)),
            "allowed_signers_not_owner_only"
        );
        assert!(last_signed(&s.state).is_none());
        // The same file, owned by a trusted user, is fine (root owns the
        // directories above the test's own).
        assert!(check_with(&s, TEXT, &[0, me], 5).is_signed());
        // Writable by the group or by others: refused.
        for mode in [0o660, 0o620, 0o602, 0o666] {
            fs::set_permissions(&s.allowed, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(
                reason(&check_with(&s, TEXT, &[0, me], 5)),
                "allowed_signers_not_owner_only",
                "{mode:o}"
            );
        }
        fs::set_permissions(&s.allowed, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(check_with(&s, TEXT, &[0, me], 5).is_signed());
        // A directory above it that group or others can write into: refused.
        for mode in [0o770, 0o707, 0o777] {
            fs::set_permissions(&s.dir.0, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(
                reason(&check_with(&s, TEXT, &[0, me], 5)),
                "allowed_signers_not_owner_only",
                "{mode:o}"
            );
        }
        fs::set_permissions(&s.dir.0, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(check_with(&s, TEXT, &[0, me], 5).is_signed());
    }

    #[test]
    fn regression_496_every_directory_above_the_file_is_checked() {
        let trusted = [0, 1234];
        assert!(!owner_only_chain(Path::new("relative/file"), &trusted));
        assert!(!owner_only_chain(Path::new("/etc/../etc/passwd"), &trusted));
        // `/tmp` is root's, but sticky and writable by everyone.
        assert!(!owner_only_chain(Path::new("/tmp/some-file"), &trusted));
        assert!(!owner_only_chain(
            Path::new("/nonexistent/sawbones/f"),
            &trusted
        ));
        // The root directory alone is root's and not writable by others.
        assert!(owner_only_chain(Path::new("/"), &trusted));
        assert!(!owner_only_chain(Path::new("/"), &[]));
    }

    // ---- #497: one bench, and never an older configuration ---------------

    #[test]
    fn regression_497_a_signature_for_another_bench_or_no_bench_is_unsigned() {
        if !have_keygen() {
            return;
        }
        let s = setup("bench");
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        let trusted = [0, me(&s)];
        let run = |signed: Option<&str>, daemon: Option<&str>| {
            let mut req = request(&s, TEXT, 5);
            req.signed_bench_id = signed;
            req.daemon_bench_id = daemon;
            verify_with(Path::new(KEYGEN), DEFAULT_DEADLINE, &trusted, &req)
        };
        assert_eq!(
            reason(&run(Some("bench-2"), Some("bench-1"))),
            "other_bench"
        );
        assert_eq!(reason(&run(None, Some("bench-1"))), "no_bench_id");
        assert_eq!(reason(&run(Some("bench-1"), None)), "no_bench_id");
        // Nothing was accepted: no text and no serial were kept.
        assert!(last_signed(&s.state).is_none());
        assert!(!s.state.join(SERIAL_FILE).exists());
        assert!(run(Some("bench-1"), Some("bench-1")).is_signed());
    }

    #[test]
    fn regression_497_an_older_signed_configuration_is_unsigned() {
        if !have_keygen() {
            return;
        }
        let s = setup("serial");
        let old = TEXT.replace("config_serial 5", "config_serial 4");
        let newer = TEXT.replace("config_serial 5", "config_serial 6");
        let sig_old = sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, &old);
        let sig_now = sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT);
        let sig_new = sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, &newer);
        let trusted = [0, me(&s)];
        // Serial 5 is accepted first and recorded.
        write_private(&s.sig_path, &sig_now);
        assert!(check_with(&s, TEXT, &trusted, 5).is_signed());
        assert_eq!(
            fs::read_to_string(s.state.join(SERIAL_FILE)).unwrap(),
            "5\n"
        );
        // The old pair verifies as a signature but is a rollback: unsigned,
        // and the record does not move.
        write_private(&s.sig_path, &sig_old);
        assert_eq!(
            reason(&check_with(&s, &old, &trusted, 4)),
            "serial_rolled_back"
        );
        assert_eq!(
            fs::read_to_string(s.state.join(SERIAL_FILE)).unwrap(),
            "5\n"
        );
        assert_eq!(last_signed(&s.state).as_deref(), Some(TEXT));
        // The same serial again (a restart) is fine, and a higher one is
        // accepted and recorded.
        write_private(&s.sig_path, &sig_now);
        assert!(check_with(&s, TEXT, &trusted, 5).is_signed());
        write_private(&s.sig_path, &sig_new);
        assert!(check_with(&s, &newer, &trusted, 6).is_signed());
        assert_eq!(
            fs::read_to_string(s.state.join(SERIAL_FILE)).unwrap(),
            "6\n"
        );
        // A signature that does not verify never moves the serial.
        write_private(&s.sig_path, &sig_now);
        assert_eq!(
            reason(&check_with(&s, &newer.replace("6", "9"), &trusted, 9)),
            "bad_signature"
        );
        assert_eq!(
            fs::read_to_string(s.state.join(SERIAL_FILE)).unwrap(),
            "6\n"
        );
    }

    #[test]
    fn regression_497_a_serial_record_that_is_not_a_number_fails_closed() {
        if !have_keygen() {
            return;
        }
        let s = setup("serial-bad");
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        let trusted = [0, me(&s)];
        for junk in ["", "five\n", "-1\n", "5 \n", "99999999999999999999999\n"] {
            write_private(&s.state.join(SERIAL_FILE), junk);
            assert_eq!(
                reason(&check_with(&s, TEXT, &trusted, 5)),
                "serial_state_bad",
                "{junk:?}"
            );
        }
        assert!(last_signed(&s.state).is_none());
    }

    #[test]
    fn the_success_line_is_read_exactly() {
        let good = b"Good \"sawbones-config\" signature for owner with ED25519 key SHA256:abcDEF123+/xyz\n";
        assert_eq!(
            good_line_key(good).as_deref(),
            Some("SHA256:abcDEF123+/xyz")
        );
        for bad in [
            &b"Good \"sawbones-config\" signature for owner with ED25519 key SHA256:abc"[..],
            b"Good \"sawbones-serial-send\" signature for owner with ED25519 key SHA256:abc\n",
            b"Good \"sawbones-config\" signature for root with ED25519 key SHA256:abc\n",
            b"Good \"sawbones-config\" signature for owner with ED25519 key MD5:abc\n",
            b"Good \"sawbones-config\" signature for owner with ED25519 key SHA256:abc\nextra\n",
            b"Good \"sawbones-config\" signature for owner with ED25519 key SHA256:abc def\n",
            b"",
        ] {
            assert!(good_line_key(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn the_signature_sits_next_to_the_file() {
        assert_eq!(
            signature_path(Path::new("/etc/sawbones/saw-bench.toml")),
            PathBuf::from("/etc/sawbones/saw-bench.toml.sig")
        );
    }

    // ---- #510 and #468: hardening ----------------------------------------

    #[test]
    fn regression_510_the_same_serial_over_another_text_is_refused() {
        if !have_keygen() {
            return;
        }
        let s = setup("swap");
        let other = TEXT.replace("poll_ms 1000", "poll_ms 2000");
        let trusted = [0, me(&s)];
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        assert!(check_with(&s, TEXT, &trusted, 5).is_signed());
        // The owner signed a second text at serial 5 too: both signatures
        // verify, and the second is a swap, not a restart.
        write_private(
            &s.sig_path,
            &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, &other),
        );
        assert_eq!(
            reason(&check_with(&s, &other, &trusted, 5)),
            "serial_text_changed"
        );
        // Nothing moved: the first text is still the record, and still
        // accepted on a restart.
        assert_eq!(last_signed(&s.state).as_deref(), Some(TEXT));
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        assert!(check_with(&s, TEXT, &trusted, 5).is_signed());
    }

    #[test]
    fn regression_510_a_crash_between_the_text_and_the_serial_is_not_a_swap() {
        if !have_keygen() {
            return;
        }
        let s = setup("crash");
        let trusted = [0, me(&s)];
        // The state a crash leaves: the new text recorded, the old serial.
        write_private(&s.state.join(SIGNED_FILE), TEXT);
        write_private(&s.state.join(SERIAL_FILE), "4\n");
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        assert!(check_with(&s, TEXT, &trusted, 5).is_signed());
        assert_eq!(
            fs::read_to_string(s.state.join(SERIAL_FILE)).unwrap(),
            "5\n"
        );
    }

    #[test]
    fn regression_510_a_signature_that_is_a_link_or_a_fifo_is_unsigned_and_never_hangs() {
        if !have_keygen() {
            return;
        }
        let s = setup("fifo");
        let trusted = [0, me(&s)];
        let real = s.dir.0.join("real.sig");
        write_private(&real, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        // A link to a good signature is refused (the allowed-signers path
        // already refused links).
        std::os::unix::fs::symlink(&real, &s.sig_path).unwrap();
        assert_eq!(
            reason(&check_with(&s, TEXT, &trusted, 5)),
            "signature_unreadable"
        );
        fs::remove_file(&s.sig_path).unwrap();
        // A FIFO in its place does not block the open.
        assert!(Command::new("mkfifo")
            .arg(&s.sig_path)
            .status()
            .unwrap()
            .success());
        let started = Instant::now();
        assert_eq!(
            reason(&check_with(&s, TEXT, &trusted, 5)),
            "signature_unreadable"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(last_signed(&s.state).is_none());
    }

    #[test]
    fn regression_468_the_deadline_covers_reading_the_output() {
        if !have_keygen() {
            return;
        }
        let s = setup("slowout");
        let trusted = [0, me(&s)];
        write_private(&s.sig_path, &sign(&s.dir.0, &s.key, CONFIG_NAMESPACE, TEXT));
        // A stand-in that exits at once but leaves a child holding standard
        // output open: the reader would wait for it.
        let prog = s.dir.0.join("leak.sh");
        fs::write(&prog, "#!/bin/sh\nsleep 5 &\nexit 0\n").unwrap();
        fs::set_permissions(&prog, fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        let got = verify_with(
            &prog,
            Duration::from_millis(400),
            &trusted,
            &request(&s, TEXT, 5),
        );
        assert_eq!(reason(&got), "verifier_failed");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn regression_468_files_a_crash_left_behind_are_swept_at_start() {
        let s = setup("sweep");
        let me_pid = std::process::id();
        let stale = [
            "config-verify-999999-0.allowed".to_owned(),
            "config-verify-999999-1.sig".to_owned(),
            "config.signed.999999.tmp".to_owned(),
            "config.serial.999999.tmp".to_owned(),
        ];
        let keep = [
            format!("config.signed.{me_pid}.tmp"),
            "config.signed".to_owned(),
            "config.serial".to_owned(),
            "captures-note".to_owned(),
        ];
        for n in stale.iter().chain(keep.iter()) {
            write_private(&s.state.join(n), "x");
        }
        // Any check sweeps first, whatever it goes on to say.
        let _ = verify_with(
            Path::new(KEYGEN),
            DEFAULT_DEADLINE,
            &[0, me(&s)],
            &Request {
                allowed_signers: None,
                ..request(&s, TEXT, 5)
            },
        );
        for n in &stale {
            assert!(!s.state.join(n).exists(), "{n} should be gone");
        }
        for n in &keep {
            assert!(s.state.join(n).exists(), "{n} should stay");
        }
    }
}
