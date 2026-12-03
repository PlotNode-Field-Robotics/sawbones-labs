//! Checking the owner's signature: the sealed [`Verifier`] trait, the real
//! [`SshKeygenVerifier`] and the fixed-argument runner it uses.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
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
    /// The bench process could change the allowed-signers file: it, or a
    /// directory between it and `/`, is owned by the process's user, or is
    /// writable by a group the process is in, or by everyone.
    #[error("the bench process could change the allowed-signers file")]
    AllowedSignersWritable,
    /// The allowed-signers path is a symbolic link.
    #[error("the allowed-signers path is a symbolic link")]
    AllowedSignersLink,
    /// The bench process runs as root, which can always rewrite the
    /// allowed-signers file. The bench runs as its own non-root user.
    #[error("the bench process must not run as root")]
    BenchIsRoot,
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

/// What a path is, for the allowed-signers protection check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeKind {
    File,
    Dir,
    Link,
    Other,
}

/// The facts the protection check needs about one path: owner, group,
/// permission bits and kind (from `lstat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodeFacts {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) mode: u32,
    pub(crate) kind: NodeKind,
}

impl NodeFacts {
    fn of(m: &fs::Metadata) -> Self {
        let t = m.file_type();
        let kind = if t.is_symlink() {
            NodeKind::Link
        } else if t.is_file() {
            NodeKind::File
        } else if t.is_dir() {
            NodeKind::Dir
        } else {
            NodeKind::Other
        };
        Self {
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode() & 0o7777,
            kind,
        }
    }
}

/// Whether a process with effective user `euid` and groups `groups` could
/// change `n`: it owns it (an owner can always change the mode), or a
/// group it is in may write it, or everyone may.
fn changeable(euid: u32, groups: &[u32], n: &NodeFacts) -> bool {
    n.uid == euid || (n.mode & 0o020 != 0 && groups.contains(&n.gid)) || n.mode & 0o002 != 0
}

/// The allowed-signers decision (R3-1 of #326), with no I/O: the bench
/// process (effective user `euid`, groups `groups`, its effective group
/// included) must not be root, `file` must be a regular file and not a
/// link, and neither it nor any directory in `ancestors` (its parent up to
/// `/`) may be changeable by the process. A world-writable directory is
/// refused even with the sticky bit.
pub(crate) fn signers_protected(
    euid: u32,
    groups: &[u32],
    file: &NodeFacts,
    ancestors: &[NodeFacts],
) -> Result<(), SetupError> {
    if euid == 0 {
        return Err(SetupError::BenchIsRoot);
    }
    match file.kind {
        NodeKind::File => {}
        NodeKind::Link => return Err(SetupError::AllowedSignersLink),
        NodeKind::Dir | NodeKind::Other => return Err(SetupError::AllowedSignersUnreadable),
    }
    if ancestors.is_empty() || ancestors.iter().any(|a| a.kind != NodeKind::Dir) {
        return Err(SetupError::AllowedSignersUnreadable);
    }
    if std::iter::once(file)
        .chain(ancestors)
        .any(|n| changeable(euid, groups, n))
    {
        return Err(SetupError::AllowedSignersWritable);
    }
    Ok(())
}

/// The I/O side of [`signers_protected`]: resolves the directory part of
/// `path` (links in it followed), `lstat`s the file and every directory up
/// to `/`, and decides for the given user and groups. Returns the resolved
/// path, which is the one `ssh-keygen` is given, so a link above it cannot
/// be moved later.
pub(crate) fn protected_signers_path(
    path: &Path,
    euid: u32,
    groups: &[u32],
) -> Result<PathBuf, SetupError> {
    let unreadable = |_| SetupError::AllowedSignersUnreadable;
    if !path.is_absolute() {
        return Err(SetupError::AllowedSignersUnreadable);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(SetupError::AllowedSignersUnreadable);
    };
    let file = fs::canonicalize(parent).map_err(unreadable)?.join(name);
    let facts = NodeFacts::of(&fs::symlink_metadata(&file).map_err(unreadable)?);
    let ancestors = file
        .ancestors()
        .skip(1)
        .map(|dir| fs::symlink_metadata(dir).map(|m| NodeFacts::of(&m)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(unreadable)?;
    signers_protected(euid, groups, &facts, &ancestors)?;
    Ok(file)
}

/// The running process's effective user and every group it is in.
fn process_ids() -> Result<(u32, Vec<u32>), SetupError> {
    let euid = rustix::process::geteuid().as_raw();
    let mut groups: Vec<u32> = rustix::process::getgroups()
        .map_err(|_| SetupError::AllowedSignersUnreadable)?
        .into_iter()
        .map(|g| g.as_raw())
        .collect();
    groups.push(rustix::process::getegid().as_raw());
    Ok((euid, groups))
}

/// Whether [`SshKeygenVerifier`]'s setup checks that the bench cannot
/// change the allowed-signers file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Protection {
    Required,
    /// Tests only: their files are owned by the test user.
    #[cfg(test)]
    SkippedForTests,
}

impl SshKeygenVerifier {
    /// Sets up a verifier.
    ///
    /// - `program`: the absolute path of `ssh-keygen` (normally
    ///   `/usr/bin/ssh-keygen`).
    /// - `allowed_signers`: OpenSSH's allowed-signers file, an absolute
    ///   path. Every line must limit its key to
    ///   `namespaces="sawbones-serial-send"`. The bench process must not be
    ///   able to change it: the process is not root, the file is a regular
    ///   file (not a link), and neither it nor any directory up to `/` is
    ///   owned by the process's user or writable by a group it is in or by
    ///   everyone. Bring-up makes it root-owned, mode 0644, in a root-owned
    ///   directory.
    /// - `principal`: the one principal accepted.
    /// - `work_dir`: a private directory where the signature is written for
    ///   `ssh-keygen` to read, and removed after.
    pub fn new(
        program: impl Into<PathBuf>,
        allowed_signers: impl Into<PathBuf>,
        principal: Ident,
        work_dir: impl Into<PathBuf>,
    ) -> Result<Self, SetupError> {
        Self::build(
            program.into(),
            allowed_signers.into(),
            principal,
            work_dir.into(),
            Protection::Required,
        )
    }

    /// [`SshKeygenVerifier::new`] without the one check that the bench
    /// cannot change the allowed-signers file: tests cannot make
    /// root-owned files. Every other check still runs. Test builds only.
    #[cfg(test)]
    pub(crate) fn new_unprotected_for_tests(
        program: impl Into<PathBuf>,
        allowed_signers: impl Into<PathBuf>,
        principal: Ident,
        work_dir: impl Into<PathBuf>,
    ) -> Result<Self, SetupError> {
        Self::build(
            program.into(),
            allowed_signers.into(),
            principal,
            work_dir.into(),
            Protection::SkippedForTests,
        )
    }

    fn build(
        program: PathBuf,
        allowed_signers: PathBuf,
        principal: Ident,
        work_dir: PathBuf,
        protection: Protection,
    ) -> Result<Self, SetupError> {
        if !program.is_absolute() || !program.is_file() {
            return Err(SetupError::BadProgram);
        }
        let allowed_signers = match protection {
            Protection::Required => {
                let (euid, groups) = process_ids()?;
                protected_signers_path(&allowed_signers, euid, &groups)?
            }
            #[cfg(test)]
            Protection::SkippedForTests => allowed_signers,
        };
        // Never through a link; the checks below are on the file opened.
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&allowed_signers)
            .map_err(|e| {
                if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
                    SetupError::AllowedSignersLink
                } else {
                    SetupError::AllowedSignersUnreadable
                }
            })?;
        let meta = file
            .metadata()
            .map_err(|_| SetupError::AllowedSignersUnreadable)?;
        if !meta.is_file() {
            return Err(SetupError::AllowedSignersUnreadable);
        }
        if meta.permissions().mode() & 0o022 != 0 {
            return Err(SetupError::AllowedSignersWritable);
        }
        if meta.len() > MAX_ALLOWED_SIGNERS_BYTES as u64 {
            return Err(SetupError::AllowedSignersMalformed);
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_ALLOWED_SIGNERS_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| SetupError::AllowedSignersUnreadable)?;
        if bytes.len() > MAX_ALLOWED_SIGNERS_BYTES {
            return Err(SetupError::AllowedSignersMalformed);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| SetupError::AllowedSignersMalformed)?;
        let fingerprints = allowed_fingerprints(text, &principal)?;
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

#[cfg(test)]
mod protection_tests {
    use super::*;

    const ME: u32 = 1000;
    const MY_GROUP: u32 = 1000;
    const BENCH_GROUP: u32 = 2000;
    const OTHER_GROUP: u32 = 3000;

    fn node(uid: u32, gid: u32, mode: u32, kind: NodeKind) -> NodeFacts {
        NodeFacts {
            uid,
            gid,
            mode,
            kind,
        }
    }

    fn root_file() -> NodeFacts {
        node(0, 0, 0o644, NodeKind::File)
    }

    fn root_dir() -> NodeFacts {
        node(0, 0, 0o755, NodeKind::Dir)
    }

    /// What, the process's user, the file, its directories, the answer.
    type Case = (
        &'static str,
        u32,
        NodeFacts,
        Vec<NodeFacts>,
        Result<(), SetupError>,
    );

    /// R3-1: the allowed-signers file decides whose signature counts, so
    /// the bench process must not be able to change it, or any directory
    /// above it, and must not be root.
    #[test]
    fn regression_326_allowed_signers_must_not_be_writable_by_the_bench() {
        let groups = [MY_GROUP, BENCH_GROUP];
        let dirs = [root_dir(), root_dir()];
        use SetupError::*;
        let cases: Vec<Case> = vec![
            (
                "root-owned 0644 under root-owned dirs",
                ME,
                root_file(),
                dirs.to_vec(),
                Ok(()),
            ),
            (
                "root-owned 0640, group we read",
                ME,
                node(0, BENCH_GROUP, 0o640, NodeKind::File),
                dirs.to_vec(),
                Ok(()),
            ),
            (
                "group-writable by a group we are not in",
                ME,
                node(0, OTHER_GROUP, 0o664, NodeKind::File),
                dirs.to_vec(),
                Ok(()),
            ),
            (
                "parent group-writable by another group",
                ME,
                root_file(),
                vec![node(0, OTHER_GROUP, 0o775, NodeKind::Dir), root_dir()],
                Ok(()),
            ),
            (
                "we are root",
                0,
                root_file(),
                dirs.to_vec(),
                Err(BenchIsRoot),
            ),
            (
                "owned by us, 0644",
                ME,
                node(ME, MY_GROUP, 0o644, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "owned by us, read-only 0444",
                ME,
                node(ME, MY_GROUP, 0o444, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "group-writable, we are in the group",
                ME,
                node(0, BENCH_GROUP, 0o664, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "world-writable",
                ME,
                node(0, 0, 0o646, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "parent owned by us",
                ME,
                root_file(),
                vec![node(ME, MY_GROUP, 0o755, NodeKind::Dir), root_dir()],
                Err(AllowedSignersWritable),
            ),
            (
                "parent group-writable, we are in it",
                ME,
                root_file(),
                vec![node(0, BENCH_GROUP, 0o775, NodeKind::Dir), root_dir()],
                Err(AllowedSignersWritable),
            ),
            (
                "parent world-writable and sticky",
                ME,
                root_file(),
                vec![node(0, 0, 0o1777, NodeKind::Dir), root_dir()],
                Err(AllowedSignersWritable),
            ),
            (
                "grandparent writable",
                ME,
                root_file(),
                vec![root_dir(), node(0, 0, 0o757, NodeKind::Dir)],
                Err(AllowedSignersWritable),
            ),
            (
                "/ owned by us",
                ME,
                root_file(),
                vec![root_dir(), node(ME, 0, 0o755, NodeKind::Dir)],
                Err(AllowedSignersWritable),
            ),
            (
                "a link",
                ME,
                node(0, 0, 0o777, NodeKind::Link),
                dirs.to_vec(),
                Err(AllowedSignersLink),
            ),
            (
                "a directory",
                ME,
                node(0, 0, 0o755, NodeKind::Dir),
                dirs.to_vec(),
                Err(AllowedSignersUnreadable),
            ),
            (
                "a device",
                ME,
                node(0, 0, 0o644, NodeKind::Other),
                dirs.to_vec(),
                Err(AllowedSignersUnreadable),
            ),
            (
                "no directories",
                ME,
                root_file(),
                vec![],
                Err(AllowedSignersUnreadable),
            ),
            (
                "an ancestor that is not a directory",
                ME,
                root_file(),
                vec![node(0, 0, 0o755, NodeKind::Link)],
                Err(AllowedSignersUnreadable),
            ),
        ];
        for (what, euid, file, ancestors, want) in cases {
            assert_eq!(
                signers_protected(euid, &groups, &file, &ancestors),
                want,
                "{what}"
            );
        }
        // Every single write bit, on the file and on each directory.
        for bit in [0o200, 0o020, 0o002] {
            let want = if bit == 0o200 {
                Ok(())
            } else {
                Err(AllowedSignersWritable)
            };
            let f = node(0, BENCH_GROUP, 0o444 | bit, NodeKind::File);
            assert_eq!(
                signers_protected(ME, &groups, &f, &dirs),
                want,
                "file {bit:o}"
            );
            let d = node(0, BENCH_GROUP, 0o555 | bit, NodeKind::Dir);
            assert_eq!(
                signers_protected(ME, &groups, &root_file(), &[d, root_dir()]),
                want,
                "dir {bit:o}"
            );
        }
    }

    /// R3-1: the I/O side feeds real metadata to the decision.
    #[test]
    fn regression_326_allowed_signers_wrapper_reads_real_metadata() {
        let tmp = crate::tests_common::TempDir::new("signers-io");
        let ours = tmp.0.join("allowed_signers");
        fs::write(&ours, b"x").unwrap();
        fs::set_permissions(&ours, fs::Permissions::from_mode(0o644)).unwrap();
        let owner = fs::metadata(&ours).unwrap().uid();
        // A file we own: refused (as root, for being root).
        let want = if owner == 0 {
            SetupError::BenchIsRoot
        } else {
            SetupError::AllowedSignersWritable
        };
        assert_eq!(protected_signers_path(&ours, owner, &[]).unwrap_err(), want);
        // Through the public constructor, with the process's real ids.
        let (euid, _) = process_ids().unwrap();
        let want = if euid == 0 {
            SetupError::BenchIsRoot
        } else {
            SetupError::AllowedSignersWritable
        };
        assert_eq!(
            SshKeygenVerifier::new("/bin/sh", &ours, Ident::new("owner").unwrap(), &tmp.0)
                .unwrap_err(),
            want
        );
        // A link, seen as a link (checked before the directories).
        let link = tmp.0.join("link");
        std::os::unix::fs::symlink(&ours, &link).unwrap();
        assert_eq!(
            protected_signers_path(&link, 4242, &[4242]).unwrap_err(),
            SetupError::AllowedSignersLink
        );
        // A relative path or a missing file is unreadable.
        assert_eq!(
            protected_signers_path(Path::new("allowed_signers"), 4242, &[4242]).unwrap_err(),
            SetupError::AllowedSignersUnreadable
        );
        assert_eq!(
            protected_signers_path(&tmp.0.join("none"), 4242, &[4242]).unwrap_err(),
            SetupError::AllowedSignersUnreadable
        );
        // A root-owned system file under root-owned directories passes for
        // an ordinary user, and resolves to itself.
        let system = Path::new("/etc/passwd");
        let m = fs::symlink_metadata(system).unwrap();
        if m.uid() == 0 && m.file_type().is_file() && m.mode() & 0o022 == 0 {
            assert_eq!(
                protected_signers_path(system, 4242, &[4242]).unwrap(),
                system
            );
            // The same file for a member of its group, were it writable,
            // or for root: refused.
            assert_eq!(
                protected_signers_path(system, 0, &[0]).unwrap_err(),
                SetupError::BenchIsRoot
            );
        }
    }
}
