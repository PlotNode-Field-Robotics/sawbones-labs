//! Stage 2 of the driver sandbox (contract section 7, item 7): after its own
//! start-up the driver installs a tight allow-list. Reads on its input pipe
//! (descriptor 0), writes on its output pipe and stderr (1 and 2), anonymous
//! memory, futexes, clocks and exit; nothing else. No `openat`, no `execve`,
//! no sockets, no new threads, no `seccomp(2)` (so the filter cannot be
//! loosened). Any other system call kills the process.
//!
//! The first stage (`saw-driver-launch`, in `sawbones-driver-host`) is a broad
//! deny-list applied before `exec`. The daemon checks, after `hello`, that
//! `/proc/<pid>/status` shows more than one filter.
//!
//! The dumpable flag is reset by `execve`, so this stage sets it again.
//!
//! Nothing here is `unsafe`: `seccompiler` and `rustix` do the system calls.

/// Why the sandbox could not be installed. Carries only our own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxError(pub String);

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SandboxError {}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux {
    use std::collections::BTreeMap;

    use rustix::process::{self, DumpableBehavior};
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    use super::SandboxError;

    #[cfg(target_arch = "x86_64")]
    const ARCH: TargetArch = TargetArch::x86_64;
    #[cfg(target_arch = "aarch64")]
    const ARCH: TargetArch = TargetArch::aarch64;

    /// System calls allowed with any arguments, by name.
    pub const ALLOWED_SYSCALLS: &[(&str, i64)] = &[
        ("close", libc::SYS_close),
        ("munmap", libc::SYS_munmap),
        ("mprotect", libc::SYS_mprotect),
        ("madvise", libc::SYS_madvise),
        ("mremap", libc::SYS_mremap),
        ("brk", libc::SYS_brk),
        ("futex", libc::SYS_futex),
        ("sched_yield", libc::SYS_sched_yield),
        ("getrandom", libc::SYS_getrandom),
        ("clock_gettime", libc::SYS_clock_gettime),
        ("clock_nanosleep", libc::SYS_clock_nanosleep),
        ("nanosleep", libc::SYS_nanosleep),
        ("restart_syscall", libc::SYS_restart_syscall),
        ("gettid", libc::SYS_gettid),
        ("getpid", libc::SYS_getpid),
        ("rt_sigreturn", libc::SYS_rt_sigreturn),
        ("rt_sigprocmask", libc::SYS_rt_sigprocmask),
        ("sigaltstack", libc::SYS_sigaltstack),
        ("exit", libc::SYS_exit),
        ("exit_group", libc::SYS_exit_group),
    ];

    /// Calls allowed only with argument `index` equal to one of the values:
    /// `(name, number, index, values)`.
    pub const ARG_RESTRICTED: &[(&str, i64, u8, &[u64])] = &[
        ("read", libc::SYS_read, 0, &[0]),
        ("write", libc::SYS_write, 0, &[1, 2]),
        // The descriptor is a C int: compare its low 32 bits with -1, so
        // only anonymous mappings.
        ("mmap", libc::SYS_mmap, 4, &[0xFFFF_FFFF]),
    ];

    fn err(what: &str, e: impl std::fmt::Display) -> SandboxError {
        SandboxError(format!("{what}: {e}"))
    }

    fn arg_rule(index: u8, value: u64) -> Result<SeccompRule, SandboxError> {
        let cond = SeccompCondition::new(index, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value)
            .map_err(|e| err("seccomp condition", e))?;
        SeccompRule::new(vec![cond]).map_err(|e| err("seccomp rule", e))
    }

    /// The allow-list filter: kill on anything not listed, and on a
    /// restricted call with an argument outside its values.
    pub fn allow_list_program() -> Result<BpfProgram, SandboxError> {
        let mut rules: BTreeMap<i64, Vec<SeccompRule>> = ALLOWED_SYSCALLS
            .iter()
            .map(|(_, nr)| (*nr, Vec::new()))
            .collect();
        for (_, nr, index, values) in ARG_RESTRICTED {
            let mut alternatives = Vec::with_capacity(values.len());
            for v in *values {
                alternatives.push(arg_rule(*index, *v)?);
            }
            rules.insert(*nr, alternatives);
        }
        let filter = SeccompFilter::new(
            rules,
            SeccompAction::KillProcess,
            SeccompAction::Allow,
            ARCH,
        )
        .map_err(|e| err("seccomp filter", e))?;
        filter.try_into().map_err(|e| err("seccomp compile", e))
    }

    /// Installs stage 2 on every thread of the process. Call it after the
    /// pipes and threads exist and before the first request is served.
    pub fn lock_down() -> Result<(), SandboxError> {
        process::set_dumpable_behavior(DumpableBehavior::NotDumpable)
            .map_err(|e| err("dumpable", e))?;
        let program = allow_list_program()?;
        // Sets no_new_privs first, then the filter on all threads.
        seccompiler::apply_filter_all_threads(&program).map_err(|e| err("seccomp install", e))
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use linux::{allow_list_program, lock_down, ALLOWED_SYSCALLS, ARG_RESTRICTED};

/// There is no stage 2 on this target, so a driver refuses to run with one
/// requested.
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub fn lock_down() -> Result<(), SandboxError> {
    Err(SandboxError(
        "no sandbox for this target: refusing to run a driver".into(),
    ))
}
