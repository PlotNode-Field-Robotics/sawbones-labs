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
/// The largest allowed-signers file or signature read, in bytes.
pub const MAX_FILE_BYTES: u64 = 16 * 1024;

const SIG_BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";

/// Why the configuration is not signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsignedReason {
    /// The daemon's configuration names no allowed-signers file (or the
    /// bench is not the daemon).
    NoAllowedSigners,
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
}

impl UnsignedReason {
    /// The reason word, in `orient`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            UnsignedReason::NoAllowedSigners => "no_allowed_signers",
            UnsignedReason::AllowedSignersBad => "allowed_signers_bad",
            UnsignedReason::NoSignature => "no_signature",
            UnsignedReason::SignatureUnreadable => "signature_unreadable",
            UnsignedReason::BadSignature => "bad_signature",
            UnsignedReason::VerifierFailed => "verifier_failed",
            UnsignedReason::VerifyOutputUnexpected => "verify_output_unexpected",
        }
    }
}

/// Every reason word, for the output schema.
pub const REASON_WORDS: [&str; 7] = [
    "no_allowed_signers",
    "allowed_signers_bad",
    "no_signature",
    "signature_unreadable",
    "bad_signature",
    "verifier_failed",
    "verify_output_unexpected",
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

fn read_capped(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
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
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let reader = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = out.take(4096).read_to_end(&mut kept);
            kept
        })
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Spawn);
            }
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(RunError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let stdout = reader
        .map(|r| r.join().unwrap_or_default())
        .unwrap_or_default();
    Ok((status.code(), stdout))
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
    let tmp = state_dir.join(format!("{SIGNED_FILE}.{}.tmp", std::process::id()));
    let result = write_signed(&tmp, state_dir, canonical);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_signed(tmp: &Path, state_dir: &Path, canonical: &str) -> io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(tmp)?;
    f.write_all(canonical.as_bytes())?;
    f.sync_all()?;
    fs::rename(tmp, state_dir.join(SIGNED_FILE))?;
    fs::File::open(state_dir)?.sync_all()
}

/// The canonical text last accepted as signed, if the state directory has
/// one.
#[must_use]
pub fn last_signed(state_dir: &Path) -> Option<String> {
    let bytes = fs::File::open(state_dir.join(SIGNED_FILE))
        .ok()
        .and_then(|f| {
            let mut b = Vec::new();
            f.take(crate::config::MAX_CONFIG_BYTES * 8)
                .read_to_end(&mut b)
                .ok()
                .map(|_| b)
        })?;
    String::from_utf8(bytes).ok()
}

/// Where the signature for the configuration at `config_path` is:
/// `<config path>.sig`.
#[must_use]
pub fn signature_path(config_path: &Path) -> PathBuf {
    let mut os = config_path.as_os_str().to_owned();
    os.push(".sig");
    PathBuf::from(os)
}

/// Checks the signature on `canonical` with the real `ssh-keygen`, and on
/// success records the text as `<state_dir>/config.signed`.
///
/// `allowed_signers` is the daemon's `config_allowed_signers`; `None` is
/// unsigned. `state_dir` must be the daemon's private state directory.
#[must_use]
pub fn verify_config(
    canonical: &str,
    sig_path: &Path,
    allowed_signers: Option<&Path>,
    state_dir: &Path,
) -> ConfigSigned {
    verify_with(
        Path::new(DEFAULT_PROGRAM),
        DEFAULT_DEADLINE,
        canonical,
        sig_path,
        allowed_signers,
        state_dir,
    )
}

/// [`verify_config`] with the program and the deadline chosen: the seam for
/// tests, which need a different deadline or a stand-in program. Nothing in
/// the daemon passes anything but the defaults.
#[must_use]
pub fn verify_with(
    program: &Path,
    deadline: Duration,
    canonical: &str,
    sig_path: &Path,
    allowed_signers: Option<&Path>,
    state_dir: &Path,
) -> ConfigSigned {
    use UnsignedReason as R;
    let no = ConfigSigned::unsigned;
    let Some(allowed) = allowed_signers else {
        return no(R::NoAllowedSigners);
    };
    // The allowed-signers file: a regular file (not a link), small, and
    // every line limited to this one namespace and principal.
    let allowed_bytes = match fs::symlink_metadata(allowed) {
        Ok(m) if m.file_type().is_file() && m.mode() & 0o022 == 0 => read_capped(allowed),
        _ => return no(R::AllowedSignersBad),
    };
    let Ok(Some(allowed_bytes)) = allowed_bytes else {
        return no(R::AllowedSignersBad);
    };
    match std::str::from_utf8(&allowed_bytes) {
        Ok(text) if allowed_signers_ok(text) => {}
        _ => return no(R::AllowedSignersBad),
    }
    match fs::metadata(sig_path) {
        Ok(m) if m.is_file() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return no(R::NoSignature),
        _ => return no(R::SignatureUnreadable),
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
    if let Err(e) = record_signed(state_dir, canonical) {
        eprintln!(
            "saw-bench: the signed configuration verified but config.signed could not be written ({}); `config diff` has nothing to compare with",
            e.kind()
        );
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
            let p = std::env::temp_dir().join(format!(
                "sawbones-config-sig-{name}-{}-{n}",
                std::process::id()
            ));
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

    const TEXT: &str = "sawbones-config canonical v1\nhost poll_ms 1000\n";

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

    fn check(s: &Setup, text: &str) -> ConfigSigned {
        verify_config(text, &s.sig_path, Some(&s.allowed), &s.state)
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
        // Only config.signed is left in the state directory.
        let left: Vec<_> = fs::read_dir(&s.state)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![OsString::from(SIGNED_FILE)]);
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
        // No allowed-signers path at all.
        assert_eq!(
            reason(&verify_config(TEXT, &s.sig_path, None, &s.state)),
            "no_allowed_signers"
        );
        // An allowed-signers file that is missing, or a link.
        let gone = s.dir.0.join("missing");
        assert_eq!(
            reason(&verify_config(TEXT, &s.sig_path, Some(&gone), &s.state)),
            "allowed_signers_bad"
        );
        let link = s.dir.0.join("link");
        std::os::unix::fs::symlink(&s.allowed, &link).unwrap();
        assert_eq!(
            reason(&verify_config(TEXT, &s.sig_path, Some(&link), &s.state)),
            "allowed_signers_bad"
        );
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
        let run = |program: &Path, deadline: Duration| {
            verify_with(program, deadline, TEXT, &sig, Some(&allowed), &state)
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
}
