//! `cortexenv-supervisor`: dedicated per-execution Linux child supervisor.
//!
//! The API process never applies namespaces or seccomp to itself. Instead it
//! spawns this small single-threaded helper, which:
//!
//! 1. forks; the supervisor parent keeps the original namespaces,
//! 2. the child enters a user namespace and unshares the mount, PID,
//!    network, UTS, and IPC namespaces, then stops itself,
//! 3. the parent writes the child's id maps (`uid_map`/`gid_map`, with
//!    `setgroups` denied) and attaches it to its cgroup (when
//!    `--cgroup-procs` is given) before it can exec anything, then resumes it,
//! 4. the resumed child forks again: the grandchild is PID 1 in the new PID
//!    namespace (an `unshare(CLONE_NEWPID)` only affects future children,
//!    never the calling process). The grandchild hardens itself (isolated
//!    mounts, rlimits, `no_new_privs`, capability drop, seccomp allowlist)
//!    and execs the runtime; the middle child waits for it and exits with
//!    its status,
//! 5. the supervisor waits for the middle child and exits with its status.
//!
//! Exit codes: `0` on success, the child's exit code when the runtime ran,
//! `128 + signal` when the child was killed by a signal, `77` when the
//! required Linux isolation is unavailable or fails in this environment
//! (fail closed — the caller must never fall back to an unrestricted
//! runtime), `2` for a usage error.
//!
//! The supervisor writes diagnostics to stderr prefixed with
//! `cortexenv-supervisor:` and never writes to stdout, so the runtime's
//! captured stdout stays clean.
#![deny(unsafe_code)]
#![warn(missing_docs)]

use std::{env, ffi::OsString, path::PathBuf};

/// Exit code used when Linux isolation is unavailable or fails.
pub const EXIT_UNAVAILABLE: i32 = 77;

/// Parsed supervisor arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorArgs {
    /// Host workspace path, validated to exist before any namespace is entered.
    pub workspace: PathBuf,
    /// Runtime root to bind read-only inside the child (for example `/usr`).
    pub runtime_root: PathBuf,
    /// Absolute path of the runtime to exec (for example `/usr/bin/python3`).
    pub runtime: PathBuf,
    /// Runtime arguments after `--` (for example `-I -S -`).
    pub runtime_args: Vec<OsString>,
    /// Memory ceiling in bytes (`RLIMIT_AS`).
    pub memory_bytes: u64,
    /// Wall-clock timeout in milliseconds (derives `RLIMIT_CPU`).
    pub timeout_ms: u64,
    /// Process/thread ceiling.
    pub process_count: u32,
    /// Open-file ceiling.
    pub file_descriptors: u64,
    /// Optional `cgroup.procs` file to attach the child to before exec.
    pub cgroup_procs: Option<PathBuf>,
    /// When set, exec `/usr/bin/true` instead of the runtime: a cheap
    /// availability probe that exercises the whole supervisor path.
    pub check: bool,
}

fn usage() -> String {
    "usage: cortexenv-supervisor --workspace <path> --runtime-root <path> \
     --runtime <path> --memory-bytes <n> --timeout-ms <n> \
     --processes <n> --fds <n> [--cgroup-procs <path>] [--check] \
     [-- <runtime args...>]"
        .to_string()
}

/// Parse supervisor arguments. Returns `None` on a usage error.
pub fn parse_args(args: Vec<OsString>) -> Option<SupervisorArgs> {
    let mut workspace: Option<PathBuf> = None;
    let mut runtime_root: Option<PathBuf> = None;
    let mut runtime: Option<PathBuf> = None;
    let mut memory_bytes: Option<u64> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut process_count: Option<u32> = None;
    let mut file_descriptors: Option<u64> = None;
    let mut cgroup_procs: Option<PathBuf> = None;
    let mut check = false;
    let mut runtime_args: Vec<OsString> = Vec::new();

    let mut items = args.into_iter().peekable();
    let _program = items.next();
    let mut after_separator = false;
    while let Some(arg) = items.next() {
        if after_separator {
            runtime_args.push(arg);
            continue;
        }
        if arg == "--" {
            after_separator = true;
            continue;
        }
        let key = arg.to_str()?;
        let take_value = |items: &mut std::iter::Peekable<std::vec::IntoIter<OsString>>| {
            items.next().map(PathBuf::from)
        };
        match key {
            "--workspace" => workspace = take_value(&mut items),
            "--runtime-root" => runtime_root = take_value(&mut items),
            "--runtime" => runtime = take_value(&mut items),
            "--cgroup-procs" => cgroup_procs = take_value(&mut items),
            "--memory-bytes" => {
                memory_bytes =
                    take_value(&mut items).and_then(|value| value.to_str()?.parse().ok());
            }
            "--timeout-ms" => {
                timeout_ms = take_value(&mut items).and_then(|value| value.to_str()?.parse().ok());
            }
            "--processes" => {
                process_count =
                    take_value(&mut items).and_then(|value| value.to_str()?.parse().ok());
            }
            "--fds" => {
                file_descriptors =
                    take_value(&mut items).and_then(|value| value.to_str()?.parse().ok());
            }
            "--check" => check = true,
            _ => return None,
        }
    }

    Some(SupervisorArgs {
        workspace: workspace?,
        runtime_root: runtime_root?,
        runtime: runtime?,
        runtime_args,
        memory_bytes: memory_bytes?,
        timeout_ms: timeout_ms?,
        process_count: process_count?,
        file_descriptors: file_descriptors?,
        cgroup_procs,
        check,
    })
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{SupervisorArgs, EXIT_UNAVAILABLE};
    use nix::{
        sched::{unshare, CloneFlags},
        sys::{
            signal::{kill, raise, Signal},
            wait::{waitpid, WaitPidFlag, WaitStatus},
        },
        unistd::{execv, fork, getegid, geteuid, ForkResult, Pid},
    };
    use sandbox_common::{ResourceLimits, SandboxError};
    use sandbox_core::linux::{harden_child_detailed, ChildIsolationConfig};
    use std::{
        ffi::CString,
        fs,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
        process::ExitCode,
    };

    fn fail(message: &str) -> ! {
        eprintln!("cortexenv-supervisor: {message}");
        std::process::exit(EXIT_UNAVAILABLE);
    }

    /// Enter the user namespace and the remaining namespaces in the child.
    /// The child does NOT write its own id maps: after `unshare`, its euid
    /// is unmapped (overflowuid) and the kernel refuses the write with
    /// EPERM in environments where the supervisor itself already runs inside
    /// a user namespace (this VM maps host uid 131072 to ns uid 0). The
    /// supervisor parent writes the maps instead; see [`write_id_maps`].
    fn enter_namespaces_child() -> Result<(), String> {
        unshare(CloneFlags::CLONE_NEWUSER)
            .map_err(|error| format!("unshare(CLONE_NEWUSER) failed: {error}"))?;
        unshare(
            CloneFlags::CLONE_NEWNS
                | CloneFlags::CLONE_NEWPID
                | CloneFlags::CLONE_NEWNET
                | CloneFlags::CLONE_NEWUTS
                | CloneFlags::CLONE_NEWIPC,
        )
        .map_err(|error| format!("unshare(mount/pid/net/uts/ipc) failed: {error}"))?;
        Ok(())
    }

    /// Write the id maps for a stopped supervisor child, from the parent.
    ///
    /// The parent still runs in the original namespaces, so its
    /// `geteuid`/`getegid` are the identities in the parent user namespace
    /// and it holds `CAP_SETUID`/`CAP_SETGID` there. `setgroups` is denied
    /// before writing `gid_map`, as the kernel requires.
    fn write_id_maps(child: Pid) -> Result<(), String> {
        let uid = geteuid().as_raw();
        let gid = getegid().as_raw();
        let pid = child.as_raw();
        let setgroups = format!("/proc/{pid}/setgroups");
        if Path::new(&setgroups).exists() {
            fs::write(&setgroups, "deny")
                .map_err(|error| format!("writing {setgroups} failed: {error}"))?;
        }
        let uid_map = format!("/proc/{pid}/uid_map");
        fs::write(&uid_map, format!("0 {uid} 1\n"))
            .map_err(|error| format!("writing {uid_map} failed: {error}"))?;
        let gid_map = format!("/proc/{pid}/gid_map");
        fs::write(&gid_map, format!("0 {gid} 1\n"))
            .map_err(|error| format!("writing {gid_map} failed: {error}"))?;
        Ok(())
    }

    /// Attach a child PID to a cgroup by writing `cgroup.procs`.
    pub fn attach_cgroup(procs: &Path, pid: i32) -> Result<(), SandboxError> {
        fs::write(procs, pid.to_string()).map_err(|_| SandboxError::Isolation)
    }

    /// Map a child's wait status to the supervisor exit code.
    pub fn exit_code_for_status(status: WaitStatus) -> Option<i32> {
        match status {
            WaitStatus::Exited(_, code) => Some(code),
            WaitStatus::Signaled(_, signal, _) => Some(128 + signal as i32),
            _ => None,
        }
    }

    /// Wait for the forked child: observe its initial stop, write its id
    /// maps and attach it to its cgroup, resume it, then wait for it to exit.
    fn supervise(child: Pid, cgroup_procs: Option<&Path>) -> i32 {
        let mut resumed = false;
        loop {
            let status = match waitpid(child, Some(WaitPidFlag::WUNTRACED)) {
                Ok(status) => status,
                Err(_) => return 1,
            };
            match status {
                WaitStatus::Stopped(_, Signal::SIGSTOP) if !resumed => {
                    if let Err(error) = write_id_maps(child) {
                        eprintln!("cortexenv-supervisor: {error}");
                        let _ = kill(child, Signal::SIGKILL);
                        let _ = waitpid(child, None);
                        return EXIT_UNAVAILABLE;
                    }
                    if let Some(procs) = cgroup_procs {
                        if attach_cgroup(procs, child.as_raw()).is_err() {
                            eprintln!(
                                "cortexenv-supervisor: could not attach child {} to cgroup",
                                child.as_raw()
                            );
                            let _ = kill(child, Signal::SIGKILL);
                            let _ = waitpid(child, None);
                            return EXIT_UNAVAILABLE;
                        }
                    }
                    if kill(child, Signal::SIGCONT).is_err() {
                        return 1;
                    }
                    resumed = true;
                }
                WaitStatus::Stopped(_, _) => {
                    // Any other stop (for example a job-control signal) is
                    // resumed so the child cannot linger stopped forever.
                    if kill(child, Signal::SIGCONT).is_err() {
                        return 1;
                    }
                }
                WaitStatus::Exited(_, code) => return code,
                WaitStatus::Signaled(_, signal, _) => return 128 + signal as i32,
                _ => continue,
            }
        }
    }

    /// Wait for a grandchild that never stops itself: block until it exits
    /// or is killed, and map that to an exit code.
    fn wait_for_grandchild(child: Pid) -> i32 {
        loop {
            match waitpid(child, None) {
                Ok(WaitStatus::Exited(_, code)) => return code,
                Ok(WaitStatus::Signaled(_, signal, _)) => return 128 + signal as i32,
                Ok(_) => continue,
                Err(_) => return 1,
            }
        }
    }

    /// `fork` is the one unsafe operation in this binary: it is called from
    /// the single-threaded supervisor before any other thread exists, and
    /// the children only stop themselves, harden, and exec.
    #[allow(unsafe_code)]
    pub fn run(args: SupervisorArgs) -> ExitCode {
        let limits = ResourceLimits {
            timeout_ms: args.timeout_ms,
            memory_bytes: args.memory_bytes,
            process_count: args.process_count,
            file_descriptors: args.file_descriptors,
            ..ResourceLimits::default()
        };
        if limits.validate().is_err() {
            eprintln!("cortexenv-supervisor: invalid resource limits");
            return ExitCode::from(2);
        }
        if !args.workspace.is_dir() || !args.runtime_root.is_dir() {
            fail("workspace or runtime root does not exist");
        }

        match unsafe { fork() } {
            Ok(ForkResult::Parent { child }) => {
                ExitCode::from(supervise(child, args.cgroup_procs.as_deref()) as u8)
            }
            Ok(ForkResult::Child) => {
                if let Err(error) = enter_namespaces_child() {
                    fail(&format!("namespace setup failed: {error}"));
                }
                // Stop immediately so the supervisor parent can write this
                // child's id maps and attach it to its cgroup before it
                // hardens or execs anything. The cgroup attachment covers
                // the grandchild too: it is forked from this child after
                // the attach, so it is born inside the cgroup.
                if raise(Signal::SIGSTOP).is_err() {
                    fail("could not stop supervisor child");
                }
                match unsafe { fork() } {
                    Ok(ForkResult::Parent { child: grandchild }) => {
                        std::process::exit(wait_for_grandchild(grandchild));
                    }
                    Ok(ForkResult::Child) => {
                        run_grandchild(&args, &limits);
                    }
                    Err(_) => fail("fork failed"),
                }
            }
            Err(_) => fail("fork failed"),
        }
    }

    /// The grandchild: PID 1 in the new PID namespace. Harden, then exec.
    fn run_grandchild(args: &SupervisorArgs, limits: &ResourceLimits) -> ! {
        let config = ChildIsolationConfig::default();
        let mounts =
            match harden_child_detailed(limits, config, &args.workspace, &args.runtime_root) {
                Ok(mounts) => mounts,
                Err(step) => fail(&format!("child hardening failed at step: {step}")),
            };
        if mounts.proc_masked {
            eprintln!(
                "cortexenv-supervisor: warning: fresh procfs mount refused, /proc masked to /proc/self only"
            );
        }
        if !mounts.root_readonly {
            eprintln!(
                "cortexenv-supervisor: warning: / remount read-only refused, host paths owned by the launching uid remain writable"
            );
        }
        if std::env::set_current_dir("/workspace").is_err() {
            fail("could not change to /workspace");
        }
        let program = if args.check {
            PathBuf::from("/usr/bin/true")
        } else {
            args.runtime.clone()
        };
        let mut argv: Vec<CString> = Vec::with_capacity(args.runtime_args.len() + 1);
        argv.push(c_string(program.as_os_str()));
        if !args.check {
            for arg in &args.runtime_args {
                argv.push(c_string(arg));
            }
        }
        let _ = execv(&argv[0], &argv);
        fail("could not exec runtime");
    }

    fn c_string(value: &std::ffi::OsStr) -> CString {
        CString::new(value.as_bytes()).unwrap_or_else(|_| CString::new("/bin/false").unwrap())
    }
}

fn main() -> std::process::ExitCode {
    let args = match parse_args(env::args_os().collect()) {
        Some(args) => args,
        None => {
            eprintln!("cortexenv-supervisor: {}", usage());
            return std::process::ExitCode::from(2);
        }
    };
    #[cfg(target_os = "linux")]
    {
        linux::run(args)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        eprintln!("cortexenv-supervisor: linux only");
        std::process::ExitCode::from(EXIT_UNAVAILABLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn arg_strings(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_full_argument_list() {
        let args = parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws",
            "--runtime-root",
            "/usr",
            "--runtime",
            "/usr/bin/python3",
            "--memory-bytes",
            "134217728",
            "--timeout-ms",
            "5000",
            "--processes",
            "32",
            "--fds",
            "64",
            "--cgroup-procs",
            "/sys/fs/cgroup/x/cgroup.procs",
            "--",
            "-I",
            "-S",
            "-",
        ]))
        .unwrap();
        assert_eq!(args.workspace, PathBuf::from("/tmp/ws"));
        assert_eq!(args.runtime_root, PathBuf::from("/usr"));
        assert_eq!(args.runtime, PathBuf::from("/usr/bin/python3"));
        assert_eq!(args.memory_bytes, 134_217_728);
        assert_eq!(args.timeout_ms, 5_000);
        assert_eq!(args.process_count, 32);
        assert_eq!(args.file_descriptors, 64);
        assert_eq!(
            args.cgroup_procs,
            Some(PathBuf::from("/sys/fs/cgroup/x/cgroup.procs"))
        );
        assert!(!args.check);
        assert_eq!(
            args.runtime_args,
            vec![
                OsString::from("-I"),
                OsString::from("-S"),
                OsString::from("-")
            ]
        );
    }

    #[test]
    fn parses_check_mode_without_runtime_args() {
        let args = parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws",
            "--runtime-root",
            "/usr",
            "--runtime",
            "/usr/bin/python3",
            "--memory-bytes",
            "134217728",
            "--timeout-ms",
            "5000",
            "--processes",
            "32",
            "--fds",
            "64",
            "--check",
        ]))
        .unwrap();
        assert!(args.check);
        assert!(args.runtime_args.is_empty());
        assert!(args.cgroup_procs.is_none());
    }

    #[test]
    fn rejects_missing_required_arguments() {
        assert!(parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws"
        ]))
        .is_none());
        assert!(parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws",
            "--runtime-root",
            "/usr",
            "--runtime",
            "/usr/bin/python3",
            "--memory-bytes",
            "not-a-number",
            "--timeout-ms",
            "5000",
            "--processes",
            "32",
            "--fds",
            "64",
        ]))
        .is_none());
        assert!(parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws",
            "--runtime-root",
            "/usr",
            "--runtime",
            "/usr/bin/python3",
            "--memory-bytes",
            "134217728",
            "--timeout-ms",
            "5000",
            "--processes",
            "32",
            "--fds",
            "64",
            "--unknown-flag",
        ]))
        .is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exit_code_mapping_covers_exit_and_signal() {
        use nix::sys::signal::Signal;
        use nix::sys::wait::WaitStatus;
        use nix::unistd::Pid;
        assert_eq!(
            linux::exit_code_for_status(WaitStatus::Exited(Pid::from_raw(1), 3)),
            Some(3)
        );
        assert_eq!(
            linux::exit_code_for_status(WaitStatus::Signaled(
                Pid::from_raw(1),
                Signal::SIGKILL,
                false
            )),
            Some(128 + 9)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn attach_cgroup_writes_pid_to_procs_file() {
        let dir = std::env::temp_dir().join(format!(
            "cortexenv-supervisor-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let procs = dir.join("cgroup.procs");
        std::fs::write(&procs, "").unwrap();
        linux::attach_cgroup(&procs, 4242).unwrap();
        assert_eq!(std::fs::read_to_string(&procs).unwrap(), "4242");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
