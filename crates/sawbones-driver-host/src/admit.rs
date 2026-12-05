//! Admission: a driver runs only if the executable and the manifest hash to
//! the values the owner's signed configuration names. The executable is read
//! once, hashed, and copied into a sealed memory file, and that copy is what
//! runs, so nothing can swap the file between the check and the start. The
//! manifest is read once, hashed, and parsed from the same buffer.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::PathBuf;

use sawbones_driver_protocol::{Manifest, ManifestError};

use crate::sha256_hex;

/// Largest executable admitted, in bytes.
pub const MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;

/// What the signed configuration says about one driver.
#[derive(Debug, Clone)]
pub struct Admission {
    /// Driver name (`vendor.family`).
    pub name: String,
    /// Driver version.
    pub version: String,
    /// Where the installed executable is.
    pub exe_path: PathBuf,
    /// Expected SHA-256 of the executable, lowercase hex.
    pub exe_sha256: String,
    /// Where the installed manifest is.
    pub manifest_path: PathBuf,
    /// Expected SHA-256 of the manifest, lowercase hex.
    pub manifest_sha256: String,
}

/// Why a driver was not admitted.
#[derive(Debug, thiserror::Error)]
pub enum AdmitError {
    /// A file could not be read.
    #[error("cannot read {what}: {detail}")]
    Io {
        /// Which file.
        what: &'static str,
        /// The operating-system message.
        detail: String,
    },
    /// The executable is over the size limit.
    #[error("the executable is over {MAX_EXECUTABLE_BYTES} bytes")]
    TooLarge,
    /// The executable's hash is not the admitted one.
    #[error("the executable's SHA-256 is not the admitted one")]
    ExecutableHash,
    /// The manifest's hash is not the admitted one.
    #[error("the manifest's SHA-256 is not the admitted one")]
    ManifestHash,
    /// The manifest is not valid.
    #[error("the manifest is not valid: {0}")]
    Manifest(#[from] ManifestError),
    /// The manifest names another driver than the admission does.
    #[error("the manifest's driver name or version is not the admitted one")]
    NameMismatch,
    /// The sealed copy could not be made.
    #[error("cannot make the sealed copy: {0}")]
    Seal(String),
}

/// A driver that passed admission: the sealed executable, the manifest bytes
/// that were hashed and the manifest parsed from them.
#[derive(Debug)]
pub struct AdmittedDriver {
    /// Driver name.
    pub name: String,
    /// Driver version.
    pub version: String,
    /// SHA-256 of the executable.
    pub exe_sha256: String,
    /// SHA-256 of the manifest.
    pub manifest_sha256: String,
    /// The manifest exactly as hashed. `describe` must answer with these.
    pub manifest_bytes: Vec<u8>,
    /// The manifest, parsed from `manifest_bytes`.
    pub manifest: Manifest,
    pub(crate) sealed: OwnedFd,
}

fn read_all(path: &PathBuf, what: &'static str, limit: u64) -> Result<Vec<u8>, AdmitError> {
    let io = |e: std::io::Error| AdmitError::Io {
        what,
        detail: e.to_string(),
    };
    let file = File::open(path).map_err(io)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 > limit {
        return Err(AdmitError::TooLarge);
    }
    Ok(bytes)
}

impl AdmittedDriver {
    /// Reads, hashes and seals. Fails closed on any mismatch.
    pub fn load(admission: &Admission) -> Result<Self, AdmitError> {
        let exe = read_all(&admission.exe_path, "executable", MAX_EXECUTABLE_BYTES)?;
        if sha256_hex(&exe) != admission.exe_sha256 {
            return Err(AdmitError::ExecutableHash);
        }
        let manifest_bytes = read_all(
            &admission.manifest_path,
            "manifest",
            sawbones_driver_protocol::MAX_MANIFEST_BYTES as u64,
        )
        .map_err(|e| match e {
            AdmitError::TooLarge => AdmitError::Manifest(ManifestError::TooLarge),
            other => other,
        })?;
        if sha256_hex(&manifest_bytes) != admission.manifest_sha256 {
            return Err(AdmitError::ManifestHash);
        }
        let manifest = Manifest::parse(&manifest_bytes)?;
        if manifest.driver.name != admission.name || manifest.driver.version != admission.version {
            return Err(AdmitError::NameMismatch);
        }
        let sealed = seal(&exe)?;
        Ok(Self {
            name: admission.name.clone(),
            version: admission.version.clone(),
            exe_sha256: admission.exe_sha256.clone(),
            manifest_sha256: admission.manifest_sha256.clone(),
            manifest_bytes,
            manifest,
            sealed,
        })
    }
}

/// Copies `bytes` into a sealed memory file: no more writes, no resizing.
#[cfg(target_os = "linux")]
fn seal(bytes: &[u8]) -> Result<OwnedFd, AdmitError> {
    use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};

    let err = |e: &dyn std::fmt::Display| AdmitError::Seal(e.to_string());
    let fd = memfd_create(
        "saw-driver",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .map_err(|e| err(&e))?;
    let mut file = File::from(fd);
    file.write_all(bytes).map_err(|e| err(&e))?;
    let fd = OwnedFd::from(file);
    fcntl_add_seals(
        &fd,
        SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
    )
    .map_err(|e| err(&e))?;
    Ok(fd)
}

#[cfg(not(target_os = "linux"))]
fn seal(_bytes: &[u8]) -> Result<OwnedFd, AdmitError> {
    Err(AdmitError::Seal("sealed memory files need Linux".into()))
}
