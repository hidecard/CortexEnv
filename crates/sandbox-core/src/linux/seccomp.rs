//! Linux seccomp-BPF policy compilation and child-thread installation.
//!
//! Policies are **allowlists**: every syscall not listed is denied with
//! `EPERM`. They must be installed in a dedicated, single-threaded child
//! before loading a runtime. Namespaces, filesystem policy, cgroups, and
//! parent supervision remain separate required controls.
//!
//! The allowlists are deliberately conservative. The Python profile is
//! wired into the native child supervisor, the WASM profile is wired
//! into the same supervisor for the `cortexenv-wasm-helper` binary, the
//! JavaScript profile is wired into the same supervisor for the
//! `cortexenv-js-helper` binary, the Shell profile is wired into
//! the same supervisor for the `bash` child, and the R, Julia, and
//! Build profiles are wired into the same supervisor for the
//! `Rscript`/`julia` children and the compile-and-run `bash` child
//! (Phase 25); all seven profiles are installed by a launch path.
//! Network syscalls (`socket`, `connect`, `bind`, `listen`, `accept`,
//! `sendto`, `recvfrom`, …) are denied in every profile, so
//! `NetworkPolicy::Deny` is enforced by the kernel, not just by convention.
//! Process-spawning syscalls (`execve`, `fork`, `clone`) are only in the
//! Python profile, because only Python runs user code that spawns children.

use sandbox_common::SandboxError;
use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, TargetArch};
use std::{collections::BTreeMap, convert::TryInto};

/// Runtime-specific seccomp profile selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeccompProfile {
    /// Allowlist for the out-of-process WASM helper
    /// (`cortexenv-wasm-helper`): the base list plus thread creation,
    /// which Wasmtime's threads and the helper's epoch-timer thread need.
    /// `execve`/`fork` stay denied: the helper never execs or forks.
    Wasm,
    /// Allowlist for the out-of-process JavaScript helper
    /// (`cortexenv-js-helper`): the base list plus thread creation, which
    /// V8's background threads and the helper's deadline-timer thread
    /// need. `execve`/`fork` stay denied: the helper never execs or forks.
    JavaScript,
    /// Allowlist for the Python child supervisor. This is the only profile
    /// installed by a launch path.
    Python,
    /// Allowlist for the Shell child supervisor (`bash`): the base list
    /// plus the same process-spawning syscalls as Python, because bash
    /// is also a process-spawning interpreter (every external command
    /// is a fork + execve). It is a separate profile so the supervisor
    /// selects it by name and future tightening can diverge it from
    /// Python without touching the Python profile.
    Shell,
    /// Allowlist for the R child supervisor (`Rscript`, Phase 25):
    /// base list plus process-spawning, like Python — R guest code
    /// can call `system()`. Separate profile so it can diverge.
    R,
    /// Allowlist for the Julia child supervisor (`julia`, Phase 25):
    /// base list plus process-spawning, like Python — Julia guest
    /// code can run external commands and its JIT needs the base
    /// list's `mmap`/`mprotect`. Separate profile so it can diverge.
    Julia,
    /// Allowlist for the compile-and-run build child (`bash` driving
    /// gcc/g++/go/rustc, Phase 25): base list plus process-spawning,
    /// because the compiler driver forks + execs its sub-tools
    /// (cc1/as/ld, compile/link actions) and then execs the built
    /// program. Separate profile so it can diverge.
    Build,
    /// Allowlist for the run child of a build profile (Phase 26,
    /// separate build/run environments): `bash` materializes the
    /// built program from stdin and `exec`s it in a fresh workspace
    /// where neither the source nor the compiler exists. Base list
    /// plus process-spawning, like Python — the built program may
    /// fork/exec. Separate profile so the run environment can be
    /// tightened independently of the build environment.
    Native,
}

/// Compile and install the selected profile on the calling thread.
///
/// The caller must first set `PR_SET_NO_NEW_PRIVS` and must be a dedicated,
/// single-threaded child that has not loaded user code. `seccompiler::apply_filter`
/// applies this filter to the current thread; future threads inherit it.
pub fn apply_seccomp_profile(profile: SeccompProfile) -> Result<(), SandboxError> {
    install_allowlist(&profile_allowlist(profile))
}

#[cfg(test)]
fn compile_seccomp_profile(profile: SeccompProfile) -> Result<BpfProgram, SandboxError> {
    compile_allowlist(&profile_allowlist(profile))
}

/// Syscalls every profile allows: plain file I/O, memory management,
/// signals, clocks, identity reads, and process/thread primitives that do
/// not create new processes, change identity, or touch the network.
fn base_allowlist() -> &'static [i64] {
    &[
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_readv,
        libc::SYS_writev,
        libc::SYS_pread64,
        libc::SYS_preadv,
        libc::SYS_preadv2,
        libc::SYS_pwrite64,
        libc::SYS_pwritev,
        libc::SYS_pwritev2,
        libc::SYS_openat,
        libc::SYS_openat2,
        libc::SYS_close,
        libc::SYS_close_range,
        libc::SYS_fstat,
        libc::SYS_newfstatat,
        libc::SYS_statx,
        libc::SYS_lstat,
        libc::SYS_stat,
        libc::SYS_lseek,
        libc::SYS_fcntl,
        libc::SYS_flock,
        libc::SYS_ftruncate,
        libc::SYS_truncate,
        libc::SYS_fallocate,
        libc::SYS_fsync,
        libc::SYS_fdatasync,
        libc::SYS_fchmod,
        libc::SYS_fchmodat,
        libc::SYS_chmod,
        libc::SYS_utimensat,
        libc::SYS_access,
        libc::SYS_faccessat,
        libc::SYS_faccessat2,
        libc::SYS_readlink,
        libc::SYS_readlinkat,
        libc::SYS_getdents64,
        libc::SYS_getdents,
        libc::SYS_unlink,
        libc::SYS_unlinkat,
        libc::SYS_mkdir,
        libc::SYS_mkdirat,
        libc::SYS_rmdir,
        libc::SYS_rename,
        libc::SYS_renameat,
        libc::SYS_renameat2,
        libc::SYS_link,
        libc::SYS_linkat,
        libc::SYS_symlink,
        libc::SYS_symlinkat,
        libc::SYS_creat,
        libc::SYS_getxattr,
        libc::SYS_lgetxattr,
        libc::SYS_fgetxattr,
        libc::SYS_listxattr,
        libc::SYS_llistxattr,
        libc::SYS_flistxattr,
        libc::SYS_sendfile,
        libc::SYS_copy_file_range,
        libc::SYS_mmap,
        libc::SYS_munmap,
        libc::SYS_mprotect,
        libc::SYS_mremap,
        libc::SYS_msync,
        libc::SYS_madvise,
        libc::SYS_mincore,
        libc::SYS_brk,
        libc::SYS_membarrier,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigpending,
        libc::SYS_rt_sigtimedwait,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
        libc::SYS_rt_sigsuspend,
        libc::SYS_sigaltstack,
        libc::SYS_pause,
        libc::SYS_ioctl,
        libc::SYS_poll,
        libc::SYS_ppoll,
        libc::SYS_select,
        libc::SYS_pselect6,
        libc::SYS_epoll_create,
        libc::SYS_epoll_create1,
        libc::SYS_epoll_ctl,
        libc::SYS_epoll_wait,
        libc::SYS_epoll_pwait,
        libc::SYS_epoll_pwait2,
        libc::SYS_eventfd,
        libc::SYS_eventfd2,
        libc::SYS_signalfd,
        libc::SYS_signalfd4,
        libc::SYS_timerfd_create,
        libc::SYS_timerfd_settime,
        libc::SYS_timerfd_gettime,
        libc::SYS_pipe,
        libc::SYS_pipe2,
        libc::SYS_dup,
        libc::SYS_dup2,
        libc::SYS_dup3,
        libc::SYS_futex,
        libc::SYS_futex_waitv,
        libc::SYS_set_robust_list,
        libc::SYS_get_robust_list,
        libc::SYS_rseq,
        libc::SYS_getpid,
        libc::SYS_getppid,
        libc::SYS_gettid,
        libc::SYS_getuid,
        libc::SYS_geteuid,
        libc::SYS_getgid,
        libc::SYS_getegid,
        libc::SYS_getgroups,
        libc::SYS_getresuid,
        libc::SYS_getresgid,
        libc::SYS_getsid,
        libc::SYS_getpgid,
        libc::SYS_getpgrp,
        libc::SYS_getcwd,
        libc::SYS_chdir,
        libc::SYS_fchdir,
        libc::SYS_umask,
        libc::SYS_getrlimit,
        libc::SYS_prlimit64,
        libc::SYS_clock_gettime,
        libc::SYS_clock_getres,
        libc::SYS_clock_nanosleep,
        libc::SYS_gettimeofday,
        libc::SYS_time,
        libc::SYS_times,
        libc::SYS_nanosleep,
        libc::SYS_alarm,
        libc::SYS_getitimer,
        libc::SYS_setitimer,
        libc::SYS_timer_create,
        libc::SYS_timer_settime,
        libc::SYS_timer_gettime,
        libc::SYS_timer_delete,
        libc::SYS_timer_getoverrun,
        libc::SYS_sched_yield,
        libc::SYS_sched_getaffinity,
        libc::SYS_sched_setaffinity,
        libc::SYS_sched_getparam,
        libc::SYS_sched_setparam,
        libc::SYS_sched_getscheduler,
        libc::SYS_sched_setscheduler,
        libc::SYS_sched_get_priority_max,
        libc::SYS_sched_get_priority_min,
        libc::SYS_sched_rr_get_interval,
        libc::SYS_sched_getattr,
        libc::SYS_sched_setattr,
        libc::SYS_getpriority,
        libc::SYS_setpriority,
        libc::SYS_getrusage,
        libc::SYS_sysinfo,
        libc::SYS_uname,
        libc::SYS_getrandom,
        libc::SYS_statfs,
        libc::SYS_fstatfs,
        libc::SYS_getcpu,
        libc::SYS_arch_prctl,
        libc::SYS_set_thread_area,
        libc::SYS_get_thread_area,
        libc::SYS_prctl,
        libc::SYS_kill,
        libc::SYS_tkill,
        libc::SYS_tgkill,
        libc::SYS_restart_syscall,
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_wait4,
        libc::SYS_waitid,
    ]
}

/// Allowlist for one profile. WASM adds thread creation to the base list:
/// the `cortexenv-wasm-helper` runs Wasmtime in-process and needs `clone`
/// for its epoch-timer thread (and for threads Wasmtime itself spawns).
/// The guest cannot issue syscalls at all — only the helper binary can
/// spawn a thread — and the PID namespace plus `RLIMIT_NPROC` still bound
/// process creation. `execve`/`fork` stay denied: the helper never execs
/// or forks. JavaScript adds the same thread-creation syscalls: the
/// `cortexenv-js-helper` runs `deno_core` in-process and V8 spawns
/// background threads (GC, optimizer) via `clone`, plus the helper's own
/// deadline-timer thread. Python adds the process-spawning syscalls.
fn profile_allowlist(profile: SeccompProfile) -> Vec<i64> {
    match profile {
        SeccompProfile::Wasm => wasm_allowlist(),
        SeccompProfile::JavaScript => javascript_allowlist(),
        SeccompProfile::Python => python_allowlist(),
        SeccompProfile::Shell => shell_allowlist(),
        SeccompProfile::R => r_allowlist(),
        SeccompProfile::Julia => julia_allowlist(),
        SeccompProfile::Build => build_allowlist(),
        SeccompProfile::Native => native_allowlist(),
    }
}

/// The WASM profile is the base allowlist plus thread creation.
fn wasm_allowlist() -> Vec<i64> {
    let mut allowed = base_allowlist().to_vec();
    allowed.extend_from_slice(&[libc::SYS_clone, libc::SYS_clone3]);
    allowed
}

/// The JavaScript profile is the base allowlist plus thread creation
/// (same shape as WASM: V8 background threads + the deadline timer).
fn javascript_allowlist() -> Vec<i64> {
    let mut allowed = base_allowlist().to_vec();
    allowed.extend_from_slice(&[libc::SYS_clone, libc::SYS_clone3]);
    allowed
}

/// The Python profile is the base allowlist plus process-spawning syscalls.
/// It is built lazily because it concatenates two static slices.
fn python_allowlist() -> Vec<i64> {
    let mut allowed = base_allowlist().to_vec();
    allowed.extend_from_slice(&[
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_fork,
        libc::SYS_vfork,
        libc::SYS_clone,
        libc::SYS_clone3,
    ]);
    allowed
}

/// The Shell profile is the base allowlist plus the same
/// process-spawning syscalls as Python: `bash -s` forks + execs every
/// external command (`echo`, `grep`, pipelines, command substitution).
/// Job-control syscalls (`setsid`, `setpgid`) stay denied — a script
/// read from stdin never needs them — so a guest cannot escape its
/// process group or take over a terminal.
fn shell_allowlist() -> Vec<i64> {
    python_allowlist()
}

/// The R profile is the base allowlist plus process-spawning: `Rscript`
/// guest code can call `system()`/`pipe()`, which fork + execve.
fn r_allowlist() -> Vec<i64> {
    python_allowlist()
}

/// The Julia profile is the base allowlist plus process-spawning:
/// Julia guest code can run external commands (backtick `run`), and
/// the JIT compiler needs the base list's `mmap`/`mprotect`/`clone`
/// (background GC/compilation threads). Network syscalls stay denied.
fn julia_allowlist() -> Vec<i64> {
    python_allowlist()
}

/// The Build profile is the base allowlist plus process-spawning: the
/// compile-and-run child is `bash` driving a compiler (gcc/g++/go/
/// rustc), whose driver forks + execs sub-tools and finally execs the
/// built program. Job-control syscalls (`setsid`, `setpgid`) stay
/// denied so neither compiler nor guest can escape the process group.
fn build_allowlist() -> Vec<i64> {
    python_allowlist()
}

/// The Native profile is the base allowlist plus process-spawning:
/// the run child is `bash` decoding + execing the built program,
/// and the program itself may fork/exec. Network syscalls stay
/// denied, and job-control syscalls (`setsid`, `setpgid`) stay
/// denied so the program cannot escape its process group.
fn native_allowlist() -> Vec<i64> {
    python_allowlist()
}

fn compile_allowlist(allowed_syscalls: &[i64]) -> Result<BpfProgram, SandboxError> {
    let rules = allowed_syscalls
        .iter()
        .copied()
        .map(|syscall| (syscall, Vec::new()))
        .collect::<BTreeMap<_, _>>();
    let target_arch: TargetArch = std::env::consts::ARCH
        .try_into()
        .map_err(|_| SandboxError::Isolation)?;
    // Mismatch (any syscall not in the allowlist) -> EPERM; a listed
    // syscall matches unconditionally (empty rule vector) -> Allow.
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        target_arch,
    )
    .map_err(|_| SandboxError::Isolation)?;

    filter.try_into().map_err(|_| SandboxError::Isolation)
}

fn install_allowlist(allowed_syscalls: &[i64]) -> Result<(), SandboxError> {
    let program = compile_allowlist(allowed_syscalls)?;
    seccompiler::apply_filter(&program).map_err(|_| SandboxError::Isolation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::unistd::getpid;

    #[test]
    fn all_profiles_compile_for_the_host_architecture() {
        assert!(compile_seccomp_profile(SeccompProfile::Wasm).is_ok());
        assert!(compile_seccomp_profile(SeccompProfile::JavaScript).is_ok());
        assert!(compile_seccomp_profile(SeccompProfile::Python).is_ok());
        assert!(compile_seccomp_profile(SeccompProfile::Shell).is_ok());
        assert!(compile_seccomp_profile(SeccompProfile::R).is_ok());
        assert!(compile_seccomp_profile(SeccompProfile::Julia).is_ok());
        assert!(compile_seccomp_profile(SeccompProfile::Build).is_ok());
        assert!(compile_seccomp_profile(SeccompProfile::Native).is_ok());
    }

    #[test]
    fn python_profile_allows_process_spawning_but_wasm_does_not() {
        let python = python_allowlist();
        for syscall in [
            libc::SYS_execve,
            libc::SYS_fork,
            libc::SYS_clone,
            libc::SYS_clone3,
        ] {
            assert!(python.contains(&syscall));
        }
        // The Shell profile spawns processes exactly like Python (bash
        // forks + execs every external command).
        let shell = shell_allowlist();
        for syscall in [
            libc::SYS_execve,
            libc::SYS_fork,
            libc::SYS_clone,
            libc::SYS_clone3,
        ] {
            assert!(shell.contains(&syscall));
        }
        assert!(!base_allowlist().contains(&libc::SYS_execve));
        assert!(!base_allowlist().contains(&libc::SYS_fork));
        // The WASM helper needs thread creation for its epoch-timer
        // thread, but never execs or forks.
        let wasm = wasm_allowlist();
        assert!(wasm.contains(&libc::SYS_clone));
        assert!(wasm.contains(&libc::SYS_clone3));
        assert!(!wasm.contains(&libc::SYS_execve));
        assert!(!wasm.contains(&libc::SYS_fork));
        // The JavaScript helper needs the same thread creation (V8
        // background threads + deadline-timer thread), but never execs
        // or forks.
        let javascript = javascript_allowlist();
        assert!(javascript.contains(&libc::SYS_clone));
        assert!(javascript.contains(&libc::SYS_clone3));
        assert!(!javascript.contains(&libc::SYS_execve));
        assert!(!javascript.contains(&libc::SYS_fork));
    }

    #[test]
    fn no_profile_allows_network_or_privilege_syscalls() {
        for allowed in [
            base_allowlist().to_vec(),
            python_allowlist(),
            shell_allowlist(),
        ] {
            for syscall in [
                libc::SYS_socket,
                libc::SYS_connect,
                libc::SYS_bind,
                libc::SYS_listen,
                libc::SYS_accept,
                libc::SYS_accept4,
                libc::SYS_sendto,
                libc::SYS_recvfrom,
                libc::SYS_mount,
                libc::SYS_umount2,
                libc::SYS_pivot_root,
                libc::SYS_chroot,
                libc::SYS_ptrace,
                libc::SYS_setns,
                libc::SYS_unshare,
                libc::SYS_bpf,
                libc::SYS_init_module,
                libc::SYS_setuid,
                libc::SYS_setgid,
                libc::SYS_capset,
                libc::SYS_reboot,
                libc::SYS_kexec_load,
                libc::SYS_swapon,
                libc::SYS_io_uring_setup,
                libc::SYS_userfaultfd,
                libc::SYS_open_by_handle_at,
                libc::SYS_seccomp,
                libc::SYS_setsid,
                libc::SYS_setpgid,
                libc::SYS_mknod,
                libc::SYS_memfd_create,
            ] {
                assert!(
                    !allowed.contains(&syscall),
                    "syscall {syscall} must not be in an allowlist"
                );
            }
        }
    }

    #[test]
    #[allow(unsafe_code)]
    fn installed_python_filter_allows_getpid_and_denies_mount_and_socket() {
        let result = std::thread::spawn(|| {
            capctl::prctl::set_no_new_privs().map_err(|_| SandboxError::Isolation)?;
            install_allowlist(&python_allowlist())?;
            // Allowed: getpid must succeed.
            if getpid().as_raw() == -1 {
                return Err(SandboxError::Isolation);
            }
            // Denied: mount must fail with EPERM (1), not EINVAL/EFAULT.
            let mount = unsafe {
                libc::mount(
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                )
            };
            if mount != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                return Err(SandboxError::Isolation);
            }
            // Denied: socket must fail with EPERM.
            let socket = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
            if socket != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
                return Err(SandboxError::Isolation);
            }
            Ok(())
        })
        .join()
        .expect("seccomp test thread must not panic");

        assert!(
            result.is_ok(),
            "the allowlist must allow getpid and deny mount/socket"
        );
    }
}
