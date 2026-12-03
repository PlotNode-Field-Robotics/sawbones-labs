//! Checking the owner's signature: the sealed [`Verifier`] trait, the real
//! [`SshKeygenVerifier`] and the fixed-argument runner it uses.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sawbones_reading::Ident;

use crate::hex;
use crate::sshsig::{self, short_type_name};

/// Most bytes kept from each of the verifier's output streams. More is a
/// refusal.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 4096;

/// How long `ssh-keygen` may run unless the caller says otherwise.
pub const DEFAULT_VERIFY_DEADLINE: Duration = Duration::from_secs(5);

/// Most bytes of an allowed-signers file.
pub const MAX_ALLOWED_SIGNERS_BYTES: usize = 64 * 1024;

/// Who signed, as the verifier found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The principal named in the allowed-signers file.
    pub principal: Ident,
    /// The signing key's fingerprint (`SHA256:...`).
    pub fingerprint: String,
}

/// Why a verifier did not say yes. No variant carries tool output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum VerifyError {
    /// The signature's key is not in the allowed-signers file.
    #[error("the signing key is not an allowed signer")]
    UnknownSigner,
    /// The tool ran and said no (non-zero exit status).
    #[error("the signature did not verify")]
    NotVerified,
    /// The tool said yes for another key than the one in the signature.
    #[error("the verified key is not the signature's key")]
    FingerprintMismatch,
    /// The signature could not be read for the pre-checks.
    #[error("the signature is malformed")]
    Malformed,
    /// The tool did not finish before its deadline and was killed.
    #[error("the verifier timed out")]
    Timeout,
    /// The tool wrote more than [`MAX_TOOL_OUTPUT_BYTES`] on a stream.
    #[error("the verifier wrote too much output")]
    OutputTooLarge,
    /// The tool exited 0 but its output was not the one success line.
    #[error("the verifier's output was not recognised")]
    UnexpectedOutput,
    /// The tool could not be run.
    #[error("the verifier could not be run")]
    Unavailable,
}

mod sealed {
    pub trait Sealed {}
}

/// Checks a signature over a message in a namespace.
///
/// Sealed: only [`SshKeygenVerifier`] (and this crate's own test double)
/// implement it, so host code cannot plug in a verifier that says yes to
/// everything.
pub trait Verifier: sealed::Sealed {
    /// Verifies `armored` over exactly `message` in `namespace`.
    fn verify(
        &self,
        namespace: &str,
        message: &[u8],
        armored: &str,
    ) -> Result<Verified, VerifyError>;
}

/// Why an [`SshKeygenVerifier`] could not be set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SetupError {
    /// The program path is not absolute or is not a file.
    #[error("the verifier program must be an absolute path to a file")]
    BadProgram,
    /// The allowed-signers file could not be read.
    #[error("the allowed-signers file could not be read")]
    AllowedSignersUnreadable,
    /// The allowed-signers file is group- or world-writable.
    #[error("the allowed-signers file is writable by group or others")]
    AllowedSignersWritable,
    /// The allowed-signers file is too large, malformed, lists no key for
    /// the principal, or a line does not limit its key to our namespace.
    #[error("the allowed-signers file is not in the accepted form")]
    AllowedSignersMalformed,
    /// The work directory is not an existing directory, or is writable by
    /// group or others.
    #[error("the work directory must exist and be private")]
    BadWorkDir,
}

/// Verifies with OpenSSH's `ssh-keygen -Y verify`, run through a fixed
/// argument list: no shell, an empty environment, working directory `/`,
/// output capped, a deadline.
#[derive(Debug)]
pub struct SshKeygenVerifier {
    program: PathBuf,
    allowed_signers: PathBuf,
    principal: Ident,
    fingerprints: BTreeSet<String>,
    work_dir: PathBuf,
    deadline: Duration,
}

impl sealed::Sealed for SshKeygenVerifier {}

static NEXT_SIG_FILE: AtomicU64 = AtomicU64::new(0);

/// Reads and checks an allowed-signers file: each non-comment line is
/// `<principal> namespaces="sawbones-serial-send" <key type> <base64> [comment]`.
/// Returns the fingerprints listed for `principal`.
fn allowed_fingerprints(text: &str, principal: &Ident) -> Result<BTreeSet<String>, SetupError> {
    let bad = SetupError::AllowedSignersMalformed;
    let want_option = format!("namespaces=\"{}\"", crate::NAMESPACE);
    let mut found = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_ascii_whitespace();
        let (Some(who), Some(option), Some(key_type), Some(b64)) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(bad);
        };
        if option != want_option {
            return Err(bad);
        }
        let blob = hex::base64_decode(b64.as_bytes()).ok_or(bad)?;
        let info_type = {
            // The blob starts with its own type name.
            let n = blob
                .get(..4)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
                .ok_or(bad)?;
            blob.get(4..4 + n).ok_or(bad)?
        };
        if info_type != key_type.as_bytes() {
            return Err(bad);
        }
        if who == principal.as_str() {
            found.insert(sshsig::fingerprint(&blob));
        }
    }
    if found.is_empty() {
        return Err(bad);
    }
    Ok(found)
}

impl SshKeygenVerifier {
    /// Sets up a verifier.
    ///
    /// - `program`: the absolute path of `ssh-keygen` (normally
    ///   `/usr/bin/ssh-keygen`).
    /// - `allowed_signers`: OpenSSH's allowed-signers file. Every line must
    ///   limit its key to `namespaces="sawbones-serial-send"`, and it must
    ///   not be group- or world-writable.
    /// - `principal`: the one principal accepted.
    /// - `work_dir`: a private directory where the signature is written for
    ///   `ssh-keygen` to read, and removed after.
    pub fn new(
        program: impl Into<PathBuf>,
        allowed_signers: impl Into<PathBuf>,
        principal: Ident,
        work_dir: impl Into<PathBuf>,
    ) -> Result<Self, SetupError> {
        let program = program.into();
        if !program.is_absolute() || !program.is_file() {
            return Err(SetupError::BadProgram);
        }
        let allowed_signers = allowed_signers.into();
        let meta =
            fs::metadata(&allowed_signers).map_err(|_| SetupError::AllowedSignersUnreadable)?;
        if !meta.is_file() {
            return Err(SetupError::AllowedSignersUnreadable);
        }
        if meta.permissions().mode() & 0o022 != 0 {
            return Err(SetupError::AllowedSignersWritable);
        }
        if meta.len() > MAX_ALLOWED_SIGNERS_BYTES as u64 {
            return Err(SetupError::AllowedSignersMalformed);
        }
        let bytes = fs::read(&allowed_signers).map_err(|_| SetupError::AllowedSignersUnreadable)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| SetupError::AllowedSignersMalformed)?;
        let fingerprints = allowed_fingerprints(text, &principal)?;
        let work_dir = work_dir.into();
        let wmeta = fs::metadata(&work_dir).map_err(|_| SetupError::BadWorkDir)?;
        if !wmeta.is_dir() || wmeta.permissions().mode() & 0o022 != 0 {
            return Err(SetupError::BadWorkDir);
        }
        Ok(Self {
            program,
            allowed_signers,
            principal,
            fingerprints,
            work_dir,
            deadline: DEFAULT_VERIFY_DEADLINE,
        })
    }

    /// The same verifier with another deadline.
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// The fingerprints the allowed-signers file lists for the principal.
    pub fn fingerprints(&self) -> &BTreeSet<String> {
        &self.fingerprints
    }

    /// Writes the signature to a fresh private file; removed on drop.
    fn signature_file(&self, armored: &str) -> Result<SigFile, VerifyError> {
        for _ in 0..16 {
            let n = NEXT_SIG_FILE.fetch_add(1, Ordering::SeqCst);
            let path = self
                .work_dir
                .join(format!("approval-{}-{n}.sig", std::process::id()));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(mut f) => {
                    let file = SigFile(path);
                    f.write_all(armored.as_bytes())
                        .and_then(|()| f.sync_data())
                        .map_err(|_| VerifyError::Unavailable)?;
                    return Ok(file);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(VerifyError::Unavailable),
            }
        }
        Err(VerifyError::Unavailable)
    }
}

struct SigFile(PathBuf);

impl Drop for SigFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Verifier for SshKeygenVerifier {
    fn verify(
        &self,
        namespace: &str,
        message: &[u8],
        armored: &str,
    ) -> Result<Verified, VerifyError> {
        let info = sshsig::inspect(armored).map_err(|_| VerifyError::Malformed)?;
        if info.namespace != namespace || namespace != crate::NAMESPACE {
            return Err(VerifyError::NotVerified);
        }
        if !self.fingerprints.contains(&info.fingerprint) {
            return Err(VerifyError::UnknownSigner);
        }
        let type_name = short_type_name(&info.key_type).ok_or(VerifyError::Malformed)?;
        let sig = self.signature_file(armored)?;
        let args: Vec<OsString> = vec![
            "-Y".into(),
            "verify".into(),
            "-f".into(),
            self.allowed_signers.clone().into(),
            "-I".into(),
            self.principal.as_str().into(),
            "-n".into(),
            namespace.into(),
            "-s".into(),
            sig.0.clone().into(),
        ];
        let out = run_fixed(&self.program, &args, message, self.deadline).map_err(|e| match e {
            RunError::Timeout => VerifyError::Timeout,
            RunError::OutputTooLarge => VerifyError::OutputTooLarge,
            RunError::Spawn | RunError::NotAbsolute => VerifyError::Unavailable,
        })?;
        drop(sig);
        if out.status != Some(0) {
            return Err(VerifyError::NotVerified);
        }
        let want = format!(
            "Good \"{namespace}\" signature for {} with {type_name} key {}\n",
            self.principal, info.fingerprint
        );
        if out.stdout == want.as_bytes() {
            return Ok(Verified {
                principal: self.principal.clone(),
                fingerprint: info.fingerprint,
            });
        }
        // A success line for some other key is worse than garbage: say so.
        let prefix = format!(
            "Good \"{namespace}\" signature for {} with ",
            self.principal
        );
        let one_line =
            out.stdout.ends_with(b"\n") && out.stdout.iter().filter(|&&b| b == b'\n').count() == 1;
        if one_line && out.stdout.starts_with(prefix.as_bytes()) {
            return Err(VerifyError::FingerprintMismatch);
        }
        Err(VerifyError::UnexpectedOutput)
    }
}

/// Why [`run_fixed`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunError {
    NotAbsolute,
    Spawn,
    Timeout,
    OutputTooLarge,
}

/// What a finished program produced.
#[derive(Debug)]
pub(crate) struct RunOutput {
    pub(crate) status: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    #[allow(dead_code)]
    pub(crate) stderr: Vec<u8>,
}

fn read_capped(mut from: impl Read) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if out.len() + n > MAX_TOOL_OUTPUT_BYTES {
                    return Err(());
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Ok(out),
        }
    }
}

/// Runs `program` with exactly `args`: no shell, an empty environment,
/// working directory `/`, `input` on standard input, each output stream
/// capped at [`MAX_TOOL_OUTPUT_BYTES`], killed at `deadline`.
pub(crate) fn run_fixed(
    program: &Path,
    args: &[OsString],
    input: &[u8],
    deadline: Duration,
) -> Result<RunOutput, RunError> {
    if !program.is_absolute() {
        return Err(RunError::NotAbsolute);
    }
    let started = Instant::now();
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| RunError::Spawn)?;
    let (tx, rx) = mpsc::channel::<(bool, Result<Vec<u8>, ()>)>();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((true, read_capped(out)));
        });
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((false, read_capped(err)));
        });
    }
    drop(tx);
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_vec();
        std::thread::spawn(move || {
            // A program that exits without reading gives a broken pipe;
            // that is its business, judged by its exit status.
            let _ = stdin.write_all(&input);
        });
    }
    let kill = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    let mut stdout = None;
    let mut stderr = None;
    while stdout.is_none() || stderr.is_none() {
        let left = deadline.saturating_sub(started.elapsed());
        match rx.recv_timeout(left) {
            Ok((is_out, Ok(bytes))) => {
                if is_out {
                    stdout = Some(bytes);
                } else {
                    stderr = Some(bytes);
                }
            }
            Ok((_, Err(()))) => {
                kill(&mut child);
                return Err(RunError::OutputTooLarge);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                kill(&mut child);
                return Err(RunError::Timeout);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Both streams closed. Wait for the exit, still within the deadline.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Ok(RunOutput {
                    status: status.code(),
                    stdout: stdout.unwrap_or_default(),
                    stderr: stderr.unwrap_or_default(),
                })
            }
            Ok(None) if started.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                kill(&mut child);
                return Err(RunError::Timeout);
            }
        }
    }
}

/// A verifier that follows a script, for this crate's tests only.
#[cfg(test)]
pub(crate) mod scripted {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    /// Each call pops the next answer and records what it was asked.
    #[derive(Debug, Default)]
    pub(crate) struct ScriptedVerifier {
        pub(crate) answers: RefCell<VecDeque<Result<Verified, VerifyError>>>,
        pub(crate) calls: RefCell<Vec<(String, Vec<u8>, String)>>,
        /// When set, stands in for the cryptography: any other message is
        /// refused, as a real signature over this message would be.
        pub(crate) signed_message: Option<Vec<u8>>,
    }

    impl ScriptedVerifier {
        pub(crate) fn new(
            answers: impl IntoIterator<Item = Result<Verified, VerifyError>>,
        ) -> Self {
            Self {
                answers: RefCell::new(answers.into_iter().collect()),
                calls: RefCell::new(Vec::new()),
                signed_message: None,
            }
        }
    }

    impl sealed::Sealed for ScriptedVerifier {}

    impl Verifier for ScriptedVerifier {
        fn verify(
            &self,
            namespace: &str,
            message: &[u8],
            armored: &str,
        ) -> Result<Verified, VerifyError> {
            self.calls.borrow_mut().push((
                namespace.to_owned(),
                message.to_vec(),
                armored.to_owned(),
            ));
            if self.signed_message.as_deref().is_some_and(|m| m != message) {
                return Err(VerifyError::NotVerified);
            }
            // An empty script says no.
            self.answers
                .borrow_mut()
                .pop_front()
                .unwrap_or(Err(VerifyError::NotVerified))
        }
    }
}
