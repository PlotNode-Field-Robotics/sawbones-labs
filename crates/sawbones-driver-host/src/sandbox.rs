//! Stage 1 of the driver sandbox (contract section 7, item 7), applied by
//! `saw-driver-launch` to itself just before it executes the driver. Every
//! part of it survives `execve`, except the dumpable flag, which the driver
//! SDK sets again in stage 2.
//!
//! What it does:
//!
//! 1. `PR_SET_PDEATHSIG` is `SIGKILL`, so the driver dies with the daemon
//!    (the signal follows the *thread* that spawned the driver: spawn from a
//!    thread that lives as long as the instrument).
//! 2. Not dumpable, no core files.
//! 3. **Reports descriptors beyond 0, 1 and 2** that are open (the launcher
//!    writes them to stderr, which the daemon keeps in the driver's log
//!    ring). Safe Rust cannot close a descriptor it did not open, the
//!    workspace forbids `unsafe`, and CI runners do leak some, so there is no
//!    `close_range` here and a leak does not stop the start. A Rust driver's
//!    stage 2 makes every such descriptor inert (`read` only on 0, `write`
//!    only on 1 and 2, no `ioctl`, `dup`, `fcntl` or `sendfile`).
//!    TODO(#534): `close_range` in the root spawner, before a driver in
//!    another language is admitted.
//! 4. A broad seccomp deny-list (`no_new_privs` first): sockets, `ptrace`,
//!    `process_vm_*`, `io_uring_*`, `userfaultfd`, `perf_event_open`, `bpf`,
//!    `keyctl` and keys, mounts, module loading, `kexec`, `personality`,
//!    `unshare`, `setns`, and `clone` with a namespace flag answer `EPERM`;
//!    `clone3` answers `ENOSYS` (its flags sit in memory the filter cannot
//!    read, so libc falls back to `clone`, which it can).
//!
//! Not done here (the follow-up root spawner, #534): a separate user, the
//! empty-environment and empty-directory part is the caller's (`Command`),
//! the cgroup limits.

/// Number of seccomp filters stage 1 installs. The daemon expects more than
/// this after `hello`, which means stage 2 is on.
pub const STAGE1_FILTERS: u32 = 2;

/// Why the sandbox could not be set up. Carries only our own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxError(pub String);

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux {
    use std::collections::BTreeMap;

    use rustix::process::{self, DumpableBehavior, Resource, Rlimit, Signal};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    use super::SandboxError;

    #[cfg(target_arch = "x86_64")]
    const ARCH: TargetArch = TargetArch::x86_64;
    #[cfg(target_arch = "aarch64")]
    const ARCH: TargetArch = TargetArch::aarch64;

    /// System calls refused outright, with `EPERM`.
    pub const DENIED_SYSCALLS: &[(&str, i64)] = &[
        ("socket", libc::SYS_socket),
        ("socketpair", libc::SYS_socketpair),
        ("connect", libc::SYS_connect),
        ("bind", libc::SYS_bind),
        ("ptrace", libc::SYS_ptrace),
        ("process_vm_readv", libc::SYS_process_vm_readv),
        ("process_vm_writev", libc::SYS_process_vm_writev),
        ("io_uring_setup", libc::SYS_io_uring_setup),
        ("io_uring_enter", libc::SYS_io_uring_enter),
        ("io_uring_register", libc::SYS_io_uring_register),
        ("userfaultfd", libc::SYS_userfaultfd),
        ("perf_event_open", libc::SYS_perf_event_open),
        ("bpf", libc::SYS_bpf),
        ("keyctl", libc::SYS_keyctl),
        ("add_key", libc::SYS_add_key),
        ("request_key", libc::SYS_request_key),
        ("mount", libc::SYS_mount),
        ("umount2", libc::SYS_umount2),
        ("pivot_root", libc::SYS_pivot_root),
        ("init_module", libc::SYS_init_module),
        ("finit_module", libc::SYS_finit_module),
        ("delete_module", libc::SYS_delete_module),
        ("kexec_load", libc::SYS_kexec_load),
        ("personality", libc::SYS_personality),
        ("unshare", libc::SYS_unshare),
        ("setns", libc::SYS_setns),
    ];

    /// Namespace flags to `clone`.
    const CLONE_NS_FLAGS: &[i32] = &[
        libc::CLONE_NEWNS,
        libc::CLONE_NEWCGROUP,
        libc::CLONE_NEWUTS,
        libc::CLONE_NEWIPC,
        libc::CLONE_NEWUSER,
        libc::CLONE_NEWPID,
        libc::CLONE_NEWNET,
    ];

    fn err(what: &str, e: impl std::fmt::Display) -> SandboxError {
        SandboxError(format!("{what}: {e}"))
    }

    /// The deny-list: `EPERM` for [`DENIED_SYSCALLS`] and for `clone` with a
    /// namespace flag; everything else allowed (the driver's own stage 2
    /// narrows that later).
    pub fn deny_list_program() -> Result<BpfProgram, SandboxError> {
        let mut rules: BTreeMap<i64, Vec<SeccompRule>> = DENIED_SYSCALLS
            .iter()
            .map(|(_, nr)| (*nr, Vec::new()))
            .collect();
        let mut clone_rules = Vec::new();
        for flag in CLONE_NS_FLAGS {
            let mask = *flag as u64;
            let cond = SeccompCondition::new(
                0,
                SeccompCmpArgLen::Qword,
                SeccompCmpOp::MaskedEq(mask),
                mask,
            )
            .map_err(|e| err("seccomp condition", e))?;
            clone_rules.push(SeccompRule::new(vec![cond]).map_err(|e| err("seccomp rule", e))?);
        }
        rules.insert(libc::SYS_clone, clone_rules);
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EPERM as u32),
            ARCH,
        )
        .map_err(|e| err("seccomp filter", e))?;
        filter.try_into().map_err(|e| err("seccomp compile", e))
    }

    /// `clone3` answers `ENOSYS`.
    pub fn clone3_program() -> Result<BpfProgram, SandboxError> {
        let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
        rules.insert(libc::SYS_clone3, Vec::new());
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::Allow,
            SeccompAction::Errno(libc::ENOSYS as u32),
            ARCH,
        )
        .map_err(|e| err("seccomp filter", e))?;
        filter.try_into().map_err(|e| err("seccomp compile", e))
    }

    /// Descriptors open besides 0, 1 and 2 (not counting the one used to
    /// list them).
    pub fn extra_descriptors() -> Result<Vec<u32>, SandboxError> {
        let mut found = Vec::new();
        let entries = std::fs::read_dir("/proc/self/fd").map_err(|e| err("listing fds", e))?;
        for entry in entries {
            let entry = entry.map_err(|e| err("listing fds", e))?;
            if let Some(n) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            {
                found.push(n);
            }
        }
        // The listing's own descriptor is closed by now; anything that no
        // longer resolves was that one.
        found.retain(|n| *n > 2 && std::fs::symlink_metadata(format!("/proc/self/fd/{n}")).is_ok());
        Ok(found)
    }

    /// Applies stage 1 to the calling thread (the launcher is single
    /// threaded). Returns the descriptors beyond 0, 1 and 2 that are open.
    pub fn apply() -> Result<Vec<u32>, SandboxError> {
        process::set_parent_process_death_signal(Some(Signal::KILL))
            .map_err(|e| err("parent death signal", e))?;
        // If the daemon died before the line above, init adopted us: stop.
        if process::getppid().is_none_or(|p| p.is_init()) {
            return Err(SandboxError("the daemon is gone".into()));
        }
        process::set_dumpable_behavior(DumpableBehavior::NotDumpable)
            .map_err(|e| err("dumpable", e))?;
        process::setrlimit(
            Resource::Core,
            Rlimit {
                current: Some(0),
                maximum: Some(0),
            },
        )
        .map_err(|e| err("RLIMIT_CORE", e))?;
        let leaked = extra_descriptors()?;
        // apply_filter sets no_new_privs first.
        seccompiler::apply_filter(&clone3_program()?).map_err(|e| err("seccomp install", e))?;
        seccompiler::apply_filter(&deny_list_program()?).map_err(|e| err("seccomp install", e))?;
        Ok(leaked)
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use linux::{
    apply as apply_stage1, clone3_program, deny_list_program, extra_descriptors, DENIED_SYSCALLS,
};

/// On other targets there is no sandbox, so the launcher refuses to run.
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub fn apply_stage1() -> Result<Vec<u32>, SandboxError> {
    Err(SandboxError(
        "no sandbox for this target: refusing to run drivers".into(),
    ))
}

/// What `/proc/<pid>/status` says about seccomp: the mode (2 is a filter)
/// and, on Linux 5.9 and later, how many filters are installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeccompStatus {
    /// `Seccomp:` value.
    pub mode: u32,
    /// `Seccomp_filters:` value.
    pub filters: u32,
}

/// Reads the seccomp lines of `/proc/<pid>/status` text.
pub fn parse_seccomp_status(status: &str) -> Option<SeccompStatus> {
    let field = |name: &str| -> Option<u32> {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.trim().parse().ok())
    };
    Some(SeccompStatus {
        mode: field("Seccomp:")?,
        filters: field("Seccomp_filters:")?,
    })
}

/// Whether the process shows the second filter: seccomp mode 2 and more
/// filters than stage 1 installs. Unreadable or missing lines count as no.
pub fn stage2_active(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| parse_seccomp_status(&s))
        .is_some_and(|s| s.mode == 2 && s.filters > STAGE1_FILTERS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines_are_read() {
        let text = "Name:\tx\nSeccomp:\t2\nSeccomp_filters:\t3\nSpeculation_Store_Bypass:\tx\n";
        assert_eq!(
            parse_seccomp_status(text),
            Some(SeccompStatus {
                mode: 2,
                filters: 3
            })
        );
        assert_eq!(parse_seccomp_status("Seccomp:\t2\n"), None);
        assert_eq!(parse_seccomp_status(""), None);
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn the_filters_compile() {
        deny_list_program().unwrap();
        clone3_program().unwrap();
    }
}
