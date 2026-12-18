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
//!    If the runtime was killed by a signal, the middle child and then the
//!    supervisor die by that same signal (see `die_by_signal`), so the
//!    runtime observes a signal death rather than a synthetic exit code.
//!    After the runtime exits, the middle child copies the runtime's
//!    `/workspace` files back into the host workspace directory before
//!    exiting, so requested artifacts survive (see `copy_workspace_back`).
//!
//! Exit codes: `0` on success, the child's exit code when the runtime ran,
//! the child was killed by a signal (the supervisor dies by the same signal,
//! so the caller observes a signal death — exit code `None` — instead of a
//! synthetic `128 + signal` code), `77` when the required Linux isolation is
//! unavailable or fails in this environment (fail closed — the caller must
//! never fall back to an unrestricted runtime), `2` for a usage error.
//!
//! After the runtime exits, the middle child copies files the runtime wrote
//! to the private `/workspace` tmpfs back into the host workspace directory
//! (bounded: regular files only, 10 MiB per file, 64 MiB total) so requested
//! artifacts survive the namespace teardown. The copy is best-effort: a
//! failure never changes the exit code.
//!
//! The supervisor writes diagnostics to stderr prefixed with
//! `cortexenv-supervisor:` and never writes to stdout, so the runtime's
//! captured stdout stays clean.
#![deny(unsafe_code)]
#![warn(missing_docs)]

#[cfg(target_os = "linux")]
use sandbox_core::linux::SeccompProfile;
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
    /// Runtime-specific seccomp allowlist. For the Python and Shell
    /// profiles the supervisor installs it in the child before exec
    /// (both profiles allow `execve`, which the exec needs). For the
    /// WASM/JavaScript profiles the supervisor does NOT install it
    /// before exec — those profiles deny `execve`, so installing them
    /// first would make the exec itself fail (EPERM, exit 77) — and the
    /// helper binary installs its own profile right after exec, before
    /// running any guest code. Defaults to the Python profile. Linux
    /// only: the seccomp profile type does not exist off Linux, and the
    /// supervisor refuses to run there anyway.
    #[cfg(target_os = "linux")]
    pub seccomp_profile: SeccompProfile,
    /// When set, a pivot_root failure fails closed (exit 77) instead of
    /// falling back to the legacy layout with a warning. The runtime
    /// passes this in `restricted` mode; trusted/dev mode keeps the
    /// warn-and-continue degradation.
    pub require_pivot: bool,
    /// When set, exec `/usr/bin/true` instead of the runtime: a cheap
    /// availability probe that exercises the whole supervisor path.
    pub check: bool,
}

fn usage() -> String {
    "usage: cortexenv-supervisor --workspace <path> --runtime-root <path> \
     --runtime <path> --memory-bytes <n> --timeout-ms <n> \
     --processes <n> --fds <n> [--cgroup-procs <path>] \
     [--seccomp-profile wasm|python|javascript|shell|r|julia|build|native] [--require-pivot] [--check] \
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
    #[cfg(target_os = "linux")]
    let mut seccomp_profile = SeccompProfile::Python;
    let mut require_pivot = false;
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
            "--seccomp-profile" => {
                let value = take_value(&mut items)
                    .and_then(|value| value.to_str().map(str::to_ascii_lowercase));
                // Linux parses the profile into the supervisor args;
                // off Linux the value is only validated (unknown
                // profiles are still usage errors) and then discarded
                // — the supervisor refuses to run there anyway.
                #[cfg(target_os = "linux")]
                {
                    seccomp_profile = match value.as_deref() {
                        Some("wasm") => SeccompProfile::Wasm,
                        Some("python") => SeccompProfile::Python,
                        Some("javascript") => SeccompProfile::JavaScript,
                        Some("shell") => SeccompProfile::Shell,
                        Some("r") => SeccompProfile::R,
                        Some("julia") => SeccompProfile::Julia,
                        Some("build") => SeccompProfile::Build,
                        Some("native") => SeccompProfile::Native,
                        _ => return None,
                    };
                }
                #[cfg(not(target_os = "linux"))]
                if !matches!(
                    value.as_deref(),
                    Some("wasm")
                        | Some("python")
                        | Some("javascript")
                        | Some("shell")
                        | Some("r")
                        | Some("julia")
                        | Some("build")
                        | Some("native")
                ) {
                    return None;
                }
            }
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
            "--require-pivot" => require_pivot = true,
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
        #[cfg(target_os = "linux")]
        seccomp_profile,
        require_pivot,
        check,
    })
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{SupervisorArgs, EXIT_UNAVAILABLE};
    use nix::{
        fcntl::{openat, OFlag},
        sched::{unshare, CloneFlags},
        sys::{
            signal::{kill, raise, Signal},
            stat::Mode,
            wait::{waitpid, WaitPidFlag, WaitStatus},
        },
        unistd::{execv, fork, getegid, geteuid, ForkResult, Pid},
    };
    use sandbox_common::{ResourceLimits, SandboxError};
    use sandbox_core::linux::{
        harden_child_detailed, ChildIsolationConfig, SeccompProfile,
        JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES,
    };
    use std::{
        ffi::CString,
        fs,
        os::unix::{
            ffi::OsStrExt,
            io::{AsRawFd, FromRawFd, RawFd},
        },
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
    ///
    /// A signal death is NOT mapped to `128 + signal` here: the caller
    /// (see `die_by_signal`) dies by the same signal instead, so the
    /// runtime observes a signal death (exit code `None`) exactly like the
    /// unsupervised path. This helper is only for the plain-exit case.
    pub fn exit_code_for_status(status: WaitStatus) -> Option<i32> {
        match status {
            WaitStatus::Exited(_, code) => Some(code),
            _ => None,
        }
    }

    /// Die by `signal` so the caller observes a signal death (no exit
    /// code) instead of a synthetic `128 + signal` code.
    ///
    /// The runtime distinguishes "killed by a signal" (`exit_code: None`)
    /// from "exited N"; the unsupervised Python path reports signal deaths
    /// that way, and the supervised path must match. The handler is reset
    /// to default and the signal unblocked first (a handler installed by
    /// the caller would otherwise swallow it). If the raise still does
    /// not terminate this process, fall back to exiting with `128 +
    /// signal` (the old behavior) rather than hanging.
    #[allow(unsafe_code)]
    fn die_by_signal(signal: Signal) -> ! {
        use nix::sys::signal::{pthread_sigmask, SigHandler, SigSet, SigmaskHow};
        use nix::unistd::getpid;
        let mut unblock = SigSet::empty();
        unblock.add(signal);
        let _ = pthread_sigmask(SigmaskHow::SIG_UNBLOCK, Some(&unblock), None);
        // nix::sys::signal::signal is unsafe: installing SIG_DFL for a
        // signal this process is about to raise on itself is safe here.
        let _ = unsafe { nix::sys::signal::signal(signal, SigHandler::SigDfl) };
        let _ = kill(getpid(), signal);
        std::process::exit(128 + signal as i32);
    }

    /// Open the host workspace directory before any namespace is entered.
    ///
    /// The descriptor is inherited across `fork` (it is `CLOEXEC`, so the
    /// exec'd runtime never sees it) and lets the middle child copy the
    /// runtime's `/workspace` files back to the host after the runtime
    /// exits — the host workspace path itself is hidden inside the mount
    /// namespace (`/tmp` is a fresh tmpfs there). `None` when the directory
    /// cannot be opened; the copy-back is then skipped, never fatal.
    #[allow(unsafe_code)]
    fn open_host_workspace(path: &Path) -> Option<RawFd> {
        let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
        let fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            None
        } else {
            Some(fd)
        }
    }

    /// Maximum bytes copied back for one artifact file (matches
    /// `ArtifactRequest::MAX_ARTIFACT_BYTES` in the runtime).
    const COPY_BACK_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
    /// Maximum total bytes copied back (matches the `/workspace` tmpfs size).
    const COPY_BACK_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
    /// Maximum files copied back per execution.
    const COPY_BACK_MAX_FILES: usize = 128;
    /// Maximum subdirectory depth copied back.
    const COPY_BACK_MAX_DEPTH: usize = 4;

    /// Running totals for a copy-back pass.
    struct CopyBackState {
        /// Bytes copied so far.
        total: u64,
        /// Files copied so far.
        files: usize,
        /// Files skipped (symlink, oversize, or a cap was reached).
        skipped: usize,
    }

    /// Copy files the runtime wrote to the private `/workspace` tmpfs back
    /// into the host workspace directory (`host_ws_fd`, opened before the
    /// fork). Best-effort: any failure is logged and ignored — the runtime
    /// treats missing artifacts as absent, never as a job failure.
    ///
    /// Only regular files are copied, symlinks are never followed (an
    /// untrusted runtime could otherwise point one at a host file), and
    /// the per-file / total / count / depth caps above apply.
    fn copy_workspace_back(host_ws_fd: RawFd) {
        let mut state = CopyBackState {
            total: 0,
            files: 0,
            skipped: 0,
        };
        copy_dir_back(Path::new("/workspace"), host_ws_fd, 0, &mut state);
        if state.skipped > 0 {
            eprintln!(
                "cortexenv-supervisor: warning: copy-back skipped {} file(s) (symlink, oversize, or cap reached)",
                state.skipped
            );
        }
    }

    /// Copy one directory of the tmpfs workspace into a host directory
    /// referred to by `dst_fd`. `depth` counts subdirectory levels below
    /// `/workspace`.
    #[allow(unsafe_code)]
    fn copy_dir_back(src: &Path, dst_fd: RawFd, depth: usize, state: &mut CopyBackState) {
        if depth > COPY_BACK_MAX_DEPTH
            || state.files >= COPY_BACK_MAX_FILES
            || state.total >= COPY_BACK_MAX_TOTAL_BYTES
        {
            return;
        }
        let Ok(entries) = fs::read_dir(src) else {
            return;
        };
        for entry in entries.flatten() {
            if state.files >= COPY_BACK_MAX_FILES || state.total >= COPY_BACK_MAX_TOTAL_BYTES {
                return;
            }
            let path = entry.path();
            let Ok(meta) = path.symlink_metadata() else {
                state.skipped += 1;
                continue;
            };
            if meta.file_type().is_symlink() {
                state.skipped += 1;
                continue;
            }
            let Some(name) = path.file_name() else {
                state.skipped += 1;
                continue;
            };
            if meta.is_dir() {
                if depth >= COPY_BACK_MAX_DEPTH {
                    state.skipped += 1;
                    continue;
                }
                if mkdirat(dst_fd, name) {
                    if let Ok(sub_fd) = openat(
                        Some(dst_fd),
                        name,
                        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
                        Mode::empty(),
                    ) {
                        copy_dir_back(&path, sub_fd, depth + 1, state);
                    }
                } else {
                    state.skipped += 1;
                }
                continue;
            }
            if !meta.is_file() {
                state.skipped += 1;
                continue;
            }
            if meta.len() > COPY_BACK_MAX_FILE_BYTES {
                state.skipped += 1;
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                state.skipped += 1;
                continue;
            };
            if bytes.len() as u64 > COPY_BACK_MAX_FILE_BYTES
                || state.total + bytes.len() as u64 > COPY_BACK_MAX_TOTAL_BYTES
            {
                state.skipped += 1;
                continue;
            }
            match openat(
                Some(dst_fd),
                name,
                OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_TRUNC | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(0o600),
            ) {
                Ok(file) => {
                    use std::io::Write;
                    // nix 0.29 openat returns a raw fd, not an OwnedFd.
                    let mut file = unsafe { fs::File::from_raw_fd(file) };
                    if file.write_all(&bytes).is_ok() {
                        state.total += bytes.len() as u64;
                        state.files += 1;
                    } else {
                        state.skipped += 1;
                    }
                }
                Err(_) => state.skipped += 1,
            }
        }
    }

    /// Create a subdirectory `name` inside the directory `dir_fd`.
    /// Returns false when the name already exists as a non-directory or
    /// the creation fails; an already-existing directory is fine.
    #[allow(unsafe_code)]
    fn mkdirat(dir_fd: RawFd, name: &std::ffi::OsStr) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let Ok(cname) = CString::new(name.as_bytes()) else {
            return false;
        };
        let rc = unsafe { libc::mkdirat(dir_fd, cname.as_ptr(), 0o700) };
        if rc == 0 {
            return true;
        }
        // EEXIST: usable only when the existing entry is a directory.
        if unsafe { *libc::__errno_location() } != libc::EEXIST {
            return false;
        }
        match openat(
            Some(dir_fd),
            name,
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        ) {
            Ok(_) => true,
            Err(_) => false,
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
                WaitStatus::Signaled(_, signal, _) => die_by_signal(signal),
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
                Ok(WaitStatus::Signaled(_, signal, _)) => die_by_signal(signal),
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
        // Opened before the fork so the middle child can copy the runtime's
        // /workspace files back to the host after the runtime exits (the
        // host path is hidden inside the mount namespace). CLOEXEC keeps
        // it out of the exec'd runtime.
        let host_ws_fd = open_host_workspace(&args.workspace);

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
                        let code = wait_for_grandchild(grandchild);
                        // The runtime is done; copy its /workspace files
                        // back to the host before the namespace (and its
                        // tmpfs) is torn down. Best-effort: never changes
                        // the exit code.
                        if let Some(fd) = host_ws_fd {
                            copy_workspace_back(fd);
                        }
                        std::process::exit(code);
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
        // The supervisor installs the seccomp filter before exec only
        // for the Python, Shell, R, Julia, Build, and Native profiles:
        // they allow `execve`, which
        // the exec needs. The WASM/JavaScript profiles deny `execve`, so
        // installing them first would make the exec itself fail (EPERM,
        // exit 77); those helpers install their own profile right after
        // exec, before running any guest code (see the helper mains).
        let config = ChildIsolationConfig {
            seccomp_profile: args.seccomp_profile,
            require_seccomp: matches!(
                args.seccomp_profile,
                SeccompProfile::Python
                    | SeccompProfile::Shell
                    | SeccompProfile::R
                    | SeccompProfile::Julia
                    | SeccompProfile::Build
                    | SeccompProfile::Native
            ),
            ..ChildIsolationConfig::default()
        };
        let mounts = match harden_child_detailed(
            limits,
            config,
            &args.workspace,
            &args.runtime_root,
            &args.runtime,
        ) {
            Ok(mounts) => mounts,
            Err(step) => fail(&format!("child hardening failed at step: {step}")),
        };
        if args.seccomp_profile == SeccompProfile::JavaScript
            && limits.memory_bytes < JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES
        {
            eprintln!(
                "cortexenv-supervisor: note: RLIMIT_AS floored to {} bytes for the JavaScript helper (V8 reserves ~1 TiB virtual); it is a virtual-space guard only, not a real-memory bound — configure a cgroup memory.max for a hard RSS limit",
                JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES
            );
        }
        if mounts.proc_masked {
            eprintln!(
                "cortexenv-supervisor: warning: fresh procfs mount refused, /proc masked to /proc/self only"
            );
        }
        if !mounts.pivot_root {
            if args.require_pivot {
                // Restricted mode: the pivot_root minimal rootfs is a
                // required isolation control. A kernel that refuses it
                // fails the execution (exit 77, mapped to
                // `SandboxError::Isolation` by the caller) instead of
                // running the runtime over the visible host root.
                fail("pivot_root minimal rootfs unavailable, failing closed in restricted mode");
            }
            eprintln!(
                "cortexenv-supervisor: warning: pivot_root minimal rootfs unavailable, host paths outside the private mounts stay visible"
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
            mounts.runtime_path.clone()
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

    #[cfg(test)]
    mod copy_back_tests {
        use super::*;

        #[test]
        fn copy_back_copies_files_skips_symlinks_and_oversize() {
            let base = std::env::temp_dir().join(format!(
                "cortexenv-copyback-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let src = base.join("src");
            let dst = base.join("dst");
            fs::create_dir_all(src.join("sub")).unwrap();
            fs::create_dir_all(&dst).unwrap();
            fs::write(src.join("ok.txt"), b"hello").unwrap();
            fs::write(src.join("sub").join("nested.txt"), b"nested").unwrap();
            std::os::unix::fs::symlink(src.join("ok.txt"), src.join("link.txt")).unwrap();
            let big = vec![0u8; (COPY_BACK_MAX_FILE_BYTES + 1) as usize];
            fs::write(src.join("big.bin"), big).unwrap();
            let dst_file = fs::File::open(&dst).unwrap();
            let mut state = CopyBackState {
                total: 0,
                files: 0,
                skipped: 0,
            };
            copy_dir_back(&src, dst_file.as_raw_fd(), 0, &mut state);
            assert_eq!(fs::read_to_string(dst.join("ok.txt")).unwrap(), "hello");
            assert_eq!(
                fs::read_to_string(dst.join("sub").join("nested.txt")).unwrap(),
                "nested"
            );
            assert!(!dst.join("link.txt").exists());
            assert!(!dst.join("big.bin").exists());
            assert_eq!(state.files, 2);
            assert!(state.skipped >= 2);
            fs::remove_dir_all(&base).unwrap();
        }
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
        // EXIT_UNAVAILABLE is 77, which fits in a u8; `ExitCode::from`
        // only accepts u8, so the cast is exact, not truncating.
        std::process::ExitCode::from(EXIT_UNAVAILABLE as u8)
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
        #[cfg(target_os = "linux")]
        assert_eq!(args.seccomp_profile, SeccompProfile::Python);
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
    fn parses_seccomp_profile_flag() {
        let args = parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws",
            "--runtime-root",
            "/usr",
            "--runtime",
            "/usr/bin/cortexenv-wasm-helper",
            "--memory-bytes",
            "134217728",
            "--timeout-ms",
            "5000",
            "--processes",
            "32",
            "--fds",
            "64",
            "--seccomp-profile",
            "wasm",
        ]))
        .unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(args.seccomp_profile, SeccompProfile::Wasm);
        let shell_args = parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws",
            "--runtime-root",
            "/usr",
            "--runtime",
            "/usr/bin/bash",
            "--memory-bytes",
            "134217728",
            "--timeout-ms",
            "5000",
            "--processes",
            "32",
            "--fds",
            "64",
            "--seccomp-profile",
            "shell",
        ]))
        .unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(shell_args.seccomp_profile, SeccompProfile::Shell);
        // Phase 26: the build profiles' run child selects `native`.
        let native_args = parse_args(arg_strings(&[
            "cortexenv-supervisor",
            "--workspace",
            "/tmp/ws",
            "--runtime-root",
            "/usr",
            "--runtime",
            "/usr/bin/bash",
            "--memory-bytes",
            "134217728",
            "--timeout-ms",
            "5000",
            "--processes",
            "32",
            "--fds",
            "64",
            "--seccomp-profile",
            "native",
        ]))
        .unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(native_args.seccomp_profile, SeccompProfile::Native);
        #[cfg(not(target_os = "linux"))]
        let _ = native_args;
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
            "--seccomp-profile",
            "node",
        ]))
        .is_none());
    }

    #[test]
    fn parses_require_pivot_flag() {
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
            "--require-pivot",
        ]))
        .unwrap();
        assert!(args.require_pivot);
        // The flag defaults off: without it a pivot refusal only warns.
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
        ]))
        .unwrap();
        assert!(!args.require_pivot);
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
    fn exit_code_mapping_returns_none_for_signal_death() {
        use nix::sys::signal::Signal;
        use nix::sys::wait::WaitStatus;
        use nix::unistd::Pid;
        assert_eq!(
            linux::exit_code_for_status(WaitStatus::Exited(Pid::from_raw(1), 3)),
            Some(3)
        );
        // A signal death has no exit code: the supervisor dies by the same
        // signal instead (die_by_signal), so the caller observes None.
        assert_eq!(
            linux::exit_code_for_status(WaitStatus::Signaled(
                Pid::from_raw(1),
                Signal::SIGKILL,
                false
            )),
            None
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
