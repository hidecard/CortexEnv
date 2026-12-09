//! Fail-closed child-side Linux hardening primitives.
//!
//! These functions are intentionally child-only. They must be called after a
//! dedicated child has been created and before the child reads or executes user
//! source. They never run from an HTTP handler or mutate the API process.
//!
//! Two entry points exist:
//!
//! * [`apply_child_isolation`] — the original single-process primitive: it
//!   unshares namespaces, applies rlimits, drops capabilities and installs
//!   seccomp in the calling process. It cannot give the caller a new PID
//!   namespace (an `unshare(CLONE_NEWPID)` only affects future children), so
//!   it is not the supervisor path.
//! * The supervisor path, used by the `cortexenv-supervisor` helper binary:
//!   [`enter_user_namespace`] + [`unshare_runtime_namespaces`] run in the
//!   supervisor before it forks; the forked child (PID 1 in the new PID
//!   namespace) then runs [`harden_child`], which prepares the isolated
//!   mounts, applies rlimits, drops capabilities, and installs the seccomp
//!   allowlist before `exec`.

use super::{seccomp::apply_seccomp_profile, SeccompProfile};
use capctl::{caps::CapState, prctl};
use nix::{
    mount::{mount, MsFlags},
    sched::{unshare, CloneFlags},
    sys::resource::{rlim_t, setrlimit, Resource},
    unistd::{getegid, geteuid},
};
use sandbox_common::{ResourceLimits, SandboxError};
use std::{fs, path::Path};

/// Maximum bytes one execution may write to a single file. There is no
/// per-request disk quota in [`ResourceLimits`]; this matches the private
/// `/workspace` tmpfs size used by the supervisor mounts.
pub const SUPERVISOR_FILE_SIZE_LIMIT_BYTES: u64 = 64 * 1024 * 1024;

/// Child-side hardening options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildIsolationConfig {
    /// Create user, mount, PID, network, UTS, and IPC namespaces.
    pub namespaces: bool,
    /// Require a usable seccomp backend before allowing execution.
    /// Only meaningful together with `seccomp_profile` for runtimes
    /// whose filter is installed before exec (Python): the
    /// WASM/JavaScript helpers install their own profile after exec,
    /// because their profiles deny `execve`.
    pub require_seccomp: bool,
    /// Runtime-specific seccomp profile to install in the child (Python
    /// only — see `require_seccomp`).
    pub seccomp_profile: SeccompProfile,
    /// Drop effective, permitted, inheritable, ambient, and bounding capabilities.
    pub drop_capabilities: bool,
    /// Map the launching uid/gid to an unprivileged identity in the user namespace.
    pub map_user_namespace: bool,
}

impl Default for ChildIsolationConfig {
    fn default() -> Self {
        Self {
            namespaces: true,
            require_seccomp: true,
            seccomp_profile: SeccompProfile::Python,
            drop_capabilities: true,
            map_user_namespace: true,
        }
    }
}

/// Apply child-side namespace, rlimit, no-new-privileges, capability, and seccomp controls.
///
/// This function must run in a dedicated, single-threaded child before the
/// runtime or user source is loaded. It installs the selected BPF filter only
/// on the calling thread; new child threads inherit it. Any missing control or
/// installation failure is returned as [`SandboxError::Isolation`].
#[cfg(target_os = "linux")]
pub fn apply_child_isolation(
    limits: &ResourceLimits,
    config: ChildIsolationConfig,
) -> Result<(), SandboxError> {
    limits.validate()?;

    if config.namespaces {
        enter_user_namespace()?;
        unshare_runtime_namespaces()?;
    }

    apply_resource_limits(limits)?;

    prctl::set_no_new_privs().map_err(|_| SandboxError::Isolation)?;

    if config.drop_capabilities {
        drop_capabilities()?;
    }

    if config.require_seccomp {
        apply_seccomp_profile(config.seccomp_profile)?;
    }

    Ok(())
}

/// Create a user namespace and map the launching identity into it.
///
/// Must run in a dedicated, single-threaded child (or the supervisor before
/// it forks). The mapping is one-to-one with the launching host identity:
/// uid 0 is only namespace-local and the capability bounding set is cleared
/// later in the same child. `setgroups` is denied before writing `gid_map`,
/// as required by the kernel for an unprivileged gid mapping.
#[cfg(target_os = "linux")]
pub fn enter_user_namespace() -> Result<(), SandboxError> {
    unshare(CloneFlags::CLONE_NEWUSER).map_err(|_| SandboxError::Isolation)?;
    map_current_user_namespace()
}

/// Create the mount, PID, network, UTS, and IPC namespaces.
///
/// These take effect immediately for the calling process, except
/// `CLONE_NEWPID`: a process that unshares the PID namespace stays in its
/// old PID namespace, and only its future children enter the new one. The
/// supervisor relies on that: it unshares here, then forks, and the forked
/// child is PID 1 in the new namespace.
#[cfg(target_os = "linux")]
pub fn unshare_runtime_namespaces() -> Result<(), SandboxError> {
    unshare(
        CloneFlags::CLONE_NEWNS
            | CloneFlags::CLONE_NEWPID
            | CloneFlags::CLONE_NEWNET
            | CloneFlags::CLONE_NEWUTS
            | CloneFlags::CLONE_NEWIPC,
    )
    .map_err(|_| SandboxError::Isolation)
}

/// Compute the kernel resource limits for one execution, without applying them.
///
/// The values are pure so tests can check them without mutating the test
/// process (rlimits are per-process, not per-thread).
/// Derive the rlimit set for already-validated limits, with an
/// explicit `RLIMIT_AS` value. Split from [`resource_limit_values`]
/// so a runtime whose virtual reservations exceed the requested limit
/// can be floored without re-validating (and rejecting) the floored
/// value: validation applies to what the caller requested.
fn resource_limit_values_for_memory(
    limits: &ResourceLimits,
    memory_bytes: u64,
) -> Vec<(Resource, rlim_t, rlim_t)> {
    vec![
        // Total virtual address space: the only memory rlimit the kernel
        // enforces. Python's own virtual size is ~15 MiB, well below the
        // 128 MiB default; cgroup `memory.max` remains the hard RSS control
        // where a delegated cgroup is available.
        (
            Resource::RLIMIT_AS,
            memory_bytes as rlim_t,
            memory_bytes as rlim_t,
        ),
        // Total CPU seconds: wall-clock timeout plus one second of slack so
        // a busy loop is killed by SIGXCPU even if the parent is slow.
        (
            Resource::RLIMIT_CPU,
            (limits.timeout_ms / 1_000 + 1) as rlim_t,
            (limits.timeout_ms / 1_000 + 1) as rlim_t,
        ),
        // Best effort: the kernel does not enforce RLIMIT_NPROC for
        // privileged uids, so the cgroup `pids.max` remains the hard control
        // where available.
        (
            Resource::RLIMIT_NPROC,
            limits.process_count as rlim_t,
            limits.process_count as rlim_t,
        ),
        (
            Resource::RLIMIT_FSIZE,
            SUPERVISOR_FILE_SIZE_LIMIT_BYTES as rlim_t,
            SUPERVISOR_FILE_SIZE_LIMIT_BYTES as rlim_t,
        ),
        (Resource::RLIMIT_CORE, 0, 0),
        (
            Resource::RLIMIT_NOFILE,
            limits.file_descriptors as rlim_t,
            limits.file_descriptors as rlim_t,
        ),
    ]
}

pub fn resource_limit_values(
    limits: &ResourceLimits,
) -> Result<Vec<(Resource, rlim_t, rlim_t)>, SandboxError> {
    resource_limit_values_for_runtime(limits, SeccompProfile::Python)
}

/// Derive the rlimit set for a runtime profile: validates the
/// requested limits, then floors `RLIMIT_AS` for profiles whose
/// runtime reserves more virtual address space than the request
/// allows (JavaScript/V8: ~1 TiB for its sandbox + cages — see
/// [`JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES`]).
pub fn resource_limit_values_for_runtime(
    limits: &ResourceLimits,
    profile: SeccompProfile,
) -> Result<Vec<(Resource, rlim_t, rlim_t)>, SandboxError> {
    limits.validate()?;
    let memory_bytes = if profile == SeccompProfile::JavaScript {
        limits
            .memory_bytes
            .max(JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES)
    } else {
        limits.memory_bytes
    };
    Ok(resource_limit_values_for_memory(limits, memory_bytes))
}

/// Apply rlimits for a runtime profile. Validates the requested limits,
/// then derives the set with the profile's `RLIMIT_AS` floor applied:
/// V8 reserves ~1 TiB of virtual address space at isolate creation
/// (sandbox + pointer-compression cages), so the JavaScript profile's
/// `RLIMIT_AS` is floored to
/// [`JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES`] — a virtual-space guard
/// only, not a real-memory bound (the hard RSS control is the cgroup
/// `memory.max` where available). WASM's reservations fit the requested
/// limit, so only JavaScript is floored.
pub fn apply_resource_limits_for_runtime(
    limits: &ResourceLimits,
    profile: SeccompProfile,
) -> Result<(), SandboxError> {
    for (resource, soft, hard) in resource_limit_values_for_runtime(limits, profile)? {
        setrlimit(resource, soft, hard).map_err(|_| SandboxError::Isolation)?;
    }
    Ok(())
}

/// Apply the computed kernel resource limits to the calling process.
#[cfg(target_os = "linux")]
pub fn apply_resource_limits(limits: &ResourceLimits) -> Result<(), SandboxError> {
    for (resource, soft, hard) in resource_limit_values(limits)? {
        setrlimit(resource, soft, hard).map_err(|_| SandboxError::Isolation)?;
    }
    Ok(())
}

/// Harden a forked supervisor child before it execs the runtime.
///
/// Runs after the child has entered its new namespaces (it is PID 1 in the
/// new PID namespace): prepare the isolated mounts, apply rlimits, set
/// `PR_SET_NO_NEW_PRIVS`, drop capabilities, and install the seccomp
/// allowlist. Any failure returns [`SandboxError::Isolation`] and the child
/// must exit without executing user code.
#[cfg(target_os = "linux")]
pub fn harden_child(
    limits: &ResourceLimits,
    config: ChildIsolationConfig,
    workspace: &Path,
    runtime_root: &Path,
    runtime: &Path,
) -> Result<(), SandboxError> {
    harden_child_detailed(limits, config, workspace, runtime_root, runtime)
        .map(|_| ())
        .map_err(|_| SandboxError::Isolation)
}

/// Harden a forked supervisor child, reporting which step failed.
///
/// The supervisor binary uses this so an operator can tell a mount failure
/// apart from a seccomp failure; the step name is diagnostic only and must
/// never be shown to untrusted callers as anything but an isolation failure.
#[cfg(target_os = "linux")]
pub fn harden_child_detailed(
    limits: &ResourceLimits,
    config: ChildIsolationConfig,
    workspace: &Path,
    runtime_root: &Path,
    runtime: &Path,
) -> Result<SupervisorMounts, &'static str> {
    let mounts = prepare_supervisor_mounts_detailed(workspace, runtime_root, runtime)?;
    apply_resource_limits_for_runtime(limits, config.seccomp_profile)
        .map_err(|_| "resource limits")?;

    prctl::set_no_new_privs().map_err(|_| "no_new_privs")?;

    if config.drop_capabilities {
        drop_capabilities().map_err(|_| "capability drop")?;
    }

    if config.require_seccomp {
        apply_seccomp_profile(config.seccomp_profile).map_err(|_| "seccomp")?;
    }

    Ok(mounts)
}

/// Drop every capability: bounding set first, then ambient, then the
/// effective/permitted/inheritable sets.
///
/// The order matters: dropping from the bounding set needs `CAP_SETPCAP`
/// in the effective set, so it must happen before the effective set is
/// emptied. (The previous order — empty first — always failed with EPERM
/// at the bounding-set step; it was never exercised by a real launch path.)
#[cfg(target_os = "linux")]
fn drop_capabilities() -> Result<(), SandboxError> {
    capctl::caps::bounding::clear().map_err(|_| SandboxError::Isolation)?;
    capctl::caps::ambient::clear().map_err(|_| SandboxError::Isolation)?;
    CapState::empty()
        .set_current()
        .map_err(|_| SandboxError::Isolation)
}

/// Prepare the isolated mount table for a forked supervisor child.
///
/// Runs after `CLONE_NEWNS` has been created in the child. It never changes
/// mounts in the API process.
///
/// The preferred layout is a pivot_root minimal rootfs: a tmpfs staging
/// root is assembled with a read-only `/usr` (the runtime root), private
/// `/tmp` (16 MiB) and `/workspace` (64 MiB) tmpfs mounts, a minimal
/// `/dev`, a fresh procfs (or `/proc` masked to `/proc/self`), an empty
/// `/etc`, and top-level `/bin`/`/lib`/`/lib64`/`/sbin` links recreated
/// into `/usr` (usrmerged systems) or bind-mounted read-only. The child
/// then pivots into that root and the old host root is detached, so host
/// paths outside those mounts are not visible at all. When the kernel
/// refuses the pivot, the child keeps the previous layout — the same
/// mounts built directly over the visible host root, with `/` remounted
/// read-only where the environment allows — and the supervisor binary
/// either fails closed (exit 77, when `--require-pivot` was passed) or
/// warns; see `SupervisorMounts::pivot_root`.
#[cfg(target_os = "linux")]
pub fn prepare_supervisor_mounts(
    workspace: &Path,
    runtime_root: &Path,
    runtime: &Path,
) -> Result<(), SandboxError> {
    prepare_supervisor_mounts_detailed(workspace, runtime_root, runtime)
        .map(|_| ())
        .map_err(|_| SandboxError::Isolation)
}

/// Outcome of [`prepare_supervisor_mounts_detailed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorMounts {
    /// True when a fresh procfs could not be mounted and `/proc` was
    /// masked to the child's own `/proc/self` instead. This happens in
    /// environments that block procfs remounts (this VM among them). Host
    /// process enumeration is still hidden, but `/proc/cpuinfo`,
    /// `/proc/meminfo`, and other host proc files are unavailable rather
    /// than visible — a documented degradation, not a silent one.
    pub proc_masked: bool,
    /// True when `/` could be remounted read-only (legacy layout only;
    /// always true after a pivot, where the old root is detached).
    /// Some environments lock the root mount, in which case host paths
    /// owned by the launching uid remain writable to the child (it still
    /// runs as an unprivileged host uid, with `/tmp`, `/workspace`,
    /// `/sys`, `/dev`, and `/usr` all privately mounted or read-only).
    /// A complete filesystem policy needs the pivot_root minimal rootfs.
    pub root_readonly: bool,
    /// True when the child now runs under the pivot_root minimal rootfs
    /// and the old host root is detached. False when the kernel refused
    /// the pivot and the child keeps the legacy layout over the visible
    /// host root; the supervisor fails closed (exit 77) in that case
    /// when `--require-pivot` was passed (restricted mode), and warns
    /// otherwise (trusted/dev mode).
    pub pivot_root: bool,
    /// Path of the runtime binary inside the child's mount namespace.
    /// A runtime outside the runtime root (for example the WASM helper,
    /// which lives in the build directory) is bind-mounted to
    /// `/cortexenv-runtime`; a runtime inside the runtime root keeps its
    /// path.
    pub runtime_path: std::path::PathBuf,
}

/// Staging path (on the host root, under `/tmp`) where the minimal
/// rootfs is assembled before the pivot.
const NEW_ROOT_STAGING: &str = "/tmp/.cortexenv-newroot";
/// Directory inside the new root that the old root is pivoted onto;
/// removed after the pivot.
const PIVOT_OLD_DIR: &str = ".old";
/// In-root path a runtime binary outside the runtime root is
/// bind-mounted to.
const OUT_OF_ROOT_RUNTIME_PATH: &str = "/cortexenv-runtime";

/// Virtual-address-space floor applied to `RLIMIT_AS` for the
/// JavaScript helper. V8 reserves ~1 TiB of virtual address space at
/// isolate creation (sandbox + pointer-compression cages); below that
/// the helper dies before running anything (`Oilpan: CagedHeap
/// reservation` — verified: fails at 64 GiB, works at 1 TiB).
/// `RLIMIT_AS` counts reservations, not use, so for JavaScript it is a
/// virtual-space guard only, not a real-memory bound: the hard RSS
/// control is the cgroup `memory.max` where a delegated cgroup is
/// available. 2 TiB gives headroom over the observed 1 TiB threshold.
pub const JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES: u64 = 2 * 1024 * 1024 * 1024 * 1024;

/// Prepare the isolated mount table, reporting which mount failed.
///
/// The supervisor binary uses this so an operator can tell a blocked proc
/// mount apart from a blocked tmpfs mount; the label is diagnostic only.
#[cfg(target_os = "linux")]
pub fn prepare_supervisor_mounts_detailed(
    workspace: &Path,
    runtime_root: &Path,
    runtime: &Path,
) -> Result<SupervisorMounts, &'static str> {
    if !workspace.is_dir() || !runtime_root.is_dir() {
        return Err("missing workspace or runtime root");
    }

    mount(
        None::<&Path>,
        Path::new("/"),
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .map_err(|_| "root private propagation")?;

    // Assemble the minimal rootfs under a staging tmpfs and try to pivot
    // into it. On any failure, fall back to the legacy layout (below)
    // with a warning from the supervisor binary.
    let staging = Path::new(NEW_ROOT_STAGING);
    let mut pivoted = false;
    let mut proc_masked = false;
    let mut runtime_path = runtime.to_path_buf();
    if fs::create_dir_all(staging).is_ok()
        && mount(
            Some("tmpfs"),
            staging,
            Some("tmpfs"),
            MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
            Some("size=1048576,mode=755"),
        )
        .is_ok()
    {
        let _ = fs::create_dir_all(staging.join(PIVOT_OLD_DIR));
        match mount_rootfs_tree(staging, runtime_root, runtime) {
            Ok((masked, translated)) => {
                proc_masked = masked;
                if try_pivot_root(staging) {
                    pivoted = true;
                    runtime_path = translated;
                }
            }
            Err(_) => { /* fall through to the legacy layout */ }
        }
        if !pivoted {
            // Hide the abandoned staging mount before building the legacy
            // layout over /tmp.
            let _ = nix::mount::umount2(staging, nix::mount::MntFlags::MNT_DETACH);
        }
    }
    if pivoted {
        return Ok(SupervisorMounts {
            proc_masked,
            root_readonly: true,
            pivot_root: true,
            runtime_path,
        });
    }

    // Legacy layout: the same mounts built directly over the visible
    // host root.
    let (masked, translated) = mount_rootfs_tree(Path::new("/"), runtime_root, runtime)?;
    proc_masked = masked;
    runtime_path = translated;

    // Non-recursive: the tmpfs mounts above keep their own flags. Some
    // environments lock the root mount; when the remount is refused, the
    // child still runs as an unprivileged host uid with the private mounts
    // above, so this degrades to a warning rather than failing the run.
    // See `SupervisorMounts::root_readonly`.
    let root_readonly = mount(
        None::<&Path>,
        Path::new("/"),
        None::<&str>,
        MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY,
        None::<&str>,
    )
    .is_ok();

    Ok(SupervisorMounts {
        proc_masked,
        root_readonly,
        pivot_root: false,
        runtime_path,
    })
}

/// Build the isolated mount tree under `root`: `/` for the legacy layout,
/// the staging tmpfs for the pivot layout.
///
/// * `{root}/tmp` and `{root}/workspace` are private tmpfs mounts
///   (16 MiB / 64 MiB); `{root}/sys` is a private tmpfs so host
///   cgroup/device state is hidden.
/// * `{root}/dev` is a private tmpfs with only null/zero/full/
///   random/urandom bind-mounted in.
/// * `{root}/proc` is a fresh procfs for the child's PID namespace, or
///   masked to `/proc/self` where the environment refuses a procfs mount.
/// * The runtime root is bind-mounted read-only at `{root}/usr`.
/// * Top-level symlinks of the host root that point into `/usr`
///   (`/bin`, `/lib`, `/lib64`, `/sbin` on usrmerged systems) are
///   recreated pointing at `{root}/usr/...`; real directories are
///   bind-mounted read-only instead, so the dynamic loader path
///   embedded in the runtime binary keeps resolving.
/// * A runtime binary outside the runtime root is bind-mounted to
///   `{root}/cortexenv-runtime`.
///
/// Returns `(proc_masked, runtime_path_inside_root)`.
#[cfg(target_os = "linux")]
fn mount_rootfs_tree(
    root: &Path,
    runtime_root: &Path,
    runtime: &Path,
) -> Result<(bool, std::path::PathBuf), &'static str> {
    let tmp = root.join("tmp");
    let workspace = root.join("workspace");
    let sys = root.join("sys");
    let dev = root.join("dev");
    let proc = root.join("proc");
    let usr = root.join("usr");
    let etc = root.join("etc");
    for dir in [&tmp, &workspace, &sys, &dev, &proc, &usr, &etc] {
        fs::create_dir_all(dir).map_err(|_| "create rootfs directory")?;
    }

    mount(
        Some("tmpfs"),
        &tmp,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
        Some("size=16777216,mode=1777"),
    )
    .map_err(|_| "tmpfs /tmp")?;
    mount(
        Some("tmpfs"),
        &workspace,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
        Some("size=67108864,mode=1777"),
    )
    .map_err(|_| "tmpfs /workspace")?;
    mount(
        Some("tmpfs"),
        &sys,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
        Some("size=1048576,mode=555"),
    )
    .map_err(|_| "tmpfs /sys")?;

    mount(
        Some("tmpfs"),
        &dev,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC,
        Some("size=1048576,mode=755"),
    )
    .map_err(|_| "tmpfs /dev")?;
    for device in ["null", "zero", "full", "random", "urandom"] {
        let target = dev.join(device);
        fs::File::create(&target).map_err(|_| "create /dev node")?;
        let source = Path::new("/dev").join(device);
        mount(
            Some(&source),
            &target,
            None::<&str>,
            MsFlags::MS_BIND,
            None::<&str>,
        )
        .map_err(|_| "bind /dev node")?;
    }

    // A fresh procfs for the child's PID namespace. Some environments block
    // procfs remounts; when that happens, mask /proc with an empty tmpfs
    // and expose only the child's own /proc/self (bound from the host proc
    // before it is hidden), so host processes stay unenumerable.
    let proc_masked = match mount(
        Some("proc"),
        &proc,
        Some("proc"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC | MsFlags::MS_NODEV,
        None::<&str>,
    ) {
        Ok(()) => false,
        Err(_) => {
            mask_proc_to_self_only(root)?;
            true
        }
    };

    mount(
        Some(runtime_root),
        &usr,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|_| "bind runtime root")?;
    mount(
        None::<&Path>,
        &usr,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|_| "remount runtime root read-only")?;

    replicate_top_level_links(root)?;
    let runtime_path = bind_runtime_into_rootfs(root, runtime_root, runtime)?;
    Ok((proc_masked, runtime_path))
}

/// Recreate the host root's top-level `/bin`, `/lib`, `/lib64`, `/sbin`
/// entries inside `root`, so the dynamic loader path embedded in the
/// runtime binary keeps resolving after a pivot.
///
/// On usrmerged systems these are symlinks into `/usr` (which the new
/// root binds); the link is recreated pointing at the same relative
/// target. On non-usrmerged systems a real directory is bind-mounted
/// read-only instead. Links pointing anywhere else are left out: they
/// would dangle after the pivot. Skipped entirely for the legacy layout
/// (`root == /`), where the host entries already exist.
#[cfg(target_os = "linux")]
fn replicate_top_level_links(root: &Path) -> Result<(), &'static str> {
    if root == Path::new("/") {
        return Ok(());
    }
    for name in ["bin", "lib", "lib64", "sbin"] {
        let host = Path::new("/").join(name);
        let target = root.join(name);
        let Ok(meta) = fs::symlink_metadata(&host) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(&host).map_err(|_| "read host symlink")?;
            // Only replicate links that stay inside /usr (the part of the
            // host root the new root binds). A link elsewhere would
            // dangle after the pivot.
            if link_target.starts_with("usr") || link_target.starts_with("/usr") {
                let _ = fs::remove_file(&target);
                std::os::unix::fs::symlink(&link_target, &target)
                    .map_err(|_| "recreate top-level symlink")?;
            }
        } else if meta.is_dir() {
            fs::create_dir_all(&target).map_err(|_| "create top-level dir")?;
            mount(
                Some(&host),
                &target,
                None::<&str>,
                MsFlags::MS_BIND | MsFlags::MS_REC,
                None::<&str>,
            )
            .map_err(|_| "bind top-level dir")?;
            mount(
                None::<&Path>,
                &target,
                None::<&str>,
                MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY | MsFlags::MS_REC,
                None::<&str>,
            )
            .map_err(|_| "remount top-level dir read-only")?;
        }
    }
    Ok(())
}

/// Decide the runtime binary's path inside the new root: unchanged when
/// it already lives under the runtime root, otherwise
/// `/cortexenv-runtime` (the caller bind-mounts the file there).
fn translate_runtime_path(runtime_root: &Path, runtime: &Path) -> std::path::PathBuf {
    if runtime.starts_with(runtime_root) {
        runtime.to_path_buf()
    } else {
        std::path::PathBuf::from(OUT_OF_ROOT_RUNTIME_PATH)
    }
}

/// Bind a runtime binary that lives outside the runtime root into the
/// rootfs, and return its in-root path. A runtime inside the runtime
/// root needs no bind: it is already reachable through the `/usr` bind.
#[cfg(target_os = "linux")]
fn bind_runtime_into_rootfs(
    root: &Path,
    runtime_root: &Path,
    runtime: &Path,
) -> Result<std::path::PathBuf, &'static str> {
    let translated = translate_runtime_path(runtime_root, runtime);
    if translated != Path::new(OUT_OF_ROOT_RUNTIME_PATH) {
        return Ok(translated);
    }
    let target = root.join("cortexenv-runtime");
    fs::File::create(&target).map_err(|_| "create runtime bind target")?;
    mount(
        Some(runtime),
        &target,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .map_err(|_| "bind runtime binary")?;
    Ok(translated)
}

/// Pivot into the assembled minimal rootfs at `new_root`.
///
/// The current working directory must be inside the new root before the
/// call (done here), so the old root can be detached afterwards without
/// stranding the process. Returns false on any failure; the caller falls
/// back to the legacy layout. `pivot_root(2)` needs `CAP_SYS_CHROOT` in
/// the user namespace that owns the mount namespace — the grandchild
/// holds it here, before capability drop.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn try_pivot_root(new_root: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let Ok(new_root_c) = CString::new(new_root.as_os_str().as_bytes()) else {
        return false;
    };
    let old_path = new_root.join(PIVOT_OLD_DIR);
    let Ok(old_c) = CString::new(old_path.as_os_str().as_bytes()) else {
        return false;
    };
    if std::env::set_current_dir(new_root).is_err() {
        return false;
    }
    // The libc crate does not expose pivot_root, so invoke the raw
    // syscall: pivot_root(new_root, put_old), both as C strings.
    // Returns 0 on success, -1 with errno on failure.
    if unsafe { libc::syscall(libc::SYS_pivot_root, new_root_c.as_ptr(), old_c.as_ptr()) } != 0 {
        return false;
    }
    if std::env::set_current_dir("/").is_err() {
        return false;
    }
    let _ = nix::mount::umount2("/.old", nix::mount::MntFlags::MNT_DETACH);
    let _ = fs::remove_dir("/.old");
    true
}

/// Mask `/proc` to the child's own `/proc/self` only.
///
/// Reads the child's host PID from the still-mounted host procfs, binds
/// that one proc directory to a staging path on the private `{root}/tmp`
/// tmpfs, mounts an empty tmpfs over `{root}/proc`, and binds the staged
/// directory to `{root}/proc/self`. Used only when a fresh procfs mount
/// is refused.
#[cfg(target_os = "linux")]
fn mask_proc_to_self_only(root: &Path) -> Result<(), &'static str> {
    let stat = fs::read_to_string("/proc/self/stat").map_err(|_| "read /proc/self/stat")?;
    let host_pid: u32 = stat
        .split_whitespace()
        .next()
        .and_then(|first| first.parse().ok())
        .ok_or("parse host pid")?;
    let staging = root.join("tmp").join(".proc-self");
    fs::create_dir_all(&staging).map_err(|_| "create /tmp/.proc-self")?;
    let source = Path::new("/proc").join(host_pid.to_string());
    mount(
        Some(&source),
        &staging,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .map_err(|_| "bind host proc dir")?;
    let proc = root.join("proc");
    mount(
        Some("tmpfs"),
        &proc,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
        Some("size=1048576,mode=555"),
    )
    .map_err(|_| "tmpfs /proc")?;
    fs::create_dir_all(proc.join("self")).map_err(|_| "create /proc/self")?;
    mount(
        Some(&staging),
        &proc.join("self"),
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .map_err(|_| "bind /proc/self")?;
    Ok(())
}

/// Prepare a private mount namespace with an explicit writable workspace and a
/// read-only runtime root.
///
/// This helper must run after `CLONE_NEWNS` has been created in the child. It
/// never changes mounts in the API process. The runtime root must already be a
/// directory supplied by the supervisor; selecting and pivoting to a minimal
/// root filesystem remains a separate launch integration step.
#[cfg(target_os = "linux")]
pub fn prepare_mount_namespace(workspace: &Path, runtime_root: &Path) -> Result<(), SandboxError> {
    if !workspace.is_dir() || !runtime_root.is_dir() {
        return Err(SandboxError::Isolation);
    }

    mount(
        None::<&Path>,
        Path::new("/"),
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .map_err(|_| SandboxError::Isolation)?;
    mount(
        Some(workspace),
        workspace,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|_| SandboxError::Isolation)?;
    mount(
        Some(runtime_root),
        runtime_root,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|_| SandboxError::Isolation)?;
    mount(
        None::<&Path>,
        runtime_root,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|_| SandboxError::Isolation)
}

/// Map the current process identity to uid/gid 0 inside its fresh user namespace.
///
/// The mapping is deliberately one-to-one with the launching host identity: uid 0
/// is only namespace-local and the capability bounding set is cleared later in the
/// same child. `setgroups` is denied before writing `gid_map`, as required by the
/// kernel for an unprivileged gid mapping.
#[cfg(target_os = "linux")]
fn map_current_user_namespace() -> Result<(), SandboxError> {
    let uid = geteuid().as_raw();
    let gid = getegid().as_raw();
    let setgroups = Path::new("/proc/self/setgroups");
    if setgroups.exists() {
        fs::write(setgroups, "deny").map_err(|_| SandboxError::Isolation)?;
    }
    write_mapping("/proc/self/uid_map", uid)?;
    write_mapping("/proc/self/gid_map", gid)
}

#[cfg(target_os = "linux")]
fn write_mapping(path: &str, host_id: u32) -> Result<(), SandboxError> {
    fs::write(path, format!("0 {host_id} 1\n")).map_err(|_| SandboxError::Isolation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_require_all_child_controls() {
        let config = ChildIsolationConfig::default();
        assert!(config.namespaces);
        assert!(config.require_seccomp);
        assert_eq!(config.seccomp_profile, SeccompProfile::Python);
        assert!(config.drop_capabilities);
        assert!(config.map_user_namespace);
    }

    #[test]
    fn resource_limit_values_derive_from_request_limits() {
        let mut limits = ResourceLimits::default();
        limits.memory_bytes = 256 * 1024 * 1024;
        limits.timeout_ms = 5_000;
        limits.process_count = 16;
        limits.file_descriptors = 32;
        let values = resource_limit_values(&limits).unwrap();
        let get = |resource| {
            values
                .iter()
                .find(|(item, _, _)| *item == resource)
                .map(|(_, soft, hard)| (*soft, *hard))
                .unwrap()
        };
        assert_eq!(
            get(Resource::RLIMIT_AS),
            (256 * 1024 * 1024, 256 * 1024 * 1024)
        );
        assert_eq!(get(Resource::RLIMIT_CPU), (6, 6));
        assert_eq!(get(Resource::RLIMIT_NPROC), (16, 16));
        assert_eq!(
            get(Resource::RLIMIT_FSIZE),
            (
                SUPERVISOR_FILE_SIZE_LIMIT_BYTES as rlim_t,
                SUPERVISOR_FILE_SIZE_LIMIT_BYTES as rlim_t
            )
        );
        assert_eq!(get(Resource::RLIMIT_CORE), (0, 0));
        assert_eq!(get(Resource::RLIMIT_NOFILE), (32, 32));
    }

    #[test]
    fn resource_limit_values_reject_invalid_limits() {
        let mut limits = ResourceLimits::default();
        limits.memory_bytes = 0;
        assert!(resource_limit_values(&limits).is_err());
    }

    #[test]
    fn javascript_profile_floors_rlimit_as_for_v8_reservations() {
        let limits = ResourceLimits::default();
        let get = |values: &[(Resource, rlim_t, rlim_t)]| {
            values
                .iter()
                .find(|(item, _, _)| *item == Resource::RLIMIT_AS)
                .map(|(_, soft, hard)| (*soft, *hard))
                .unwrap()
        };
        // The requested 128 MiB would kill V8 at isolate creation
        // (its sandbox + cages reserve ~1 TiB virtual), so the
        // JavaScript profile floors RLIMIT_AS to 2 TiB.
        assert_eq!(
            get(&resource_limit_values_for_runtime(&limits, SeccompProfile::JavaScript).unwrap()),
            (
                JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES as rlim_t,
                JAVASCRIPT_HELPER_VIRTUAL_FLOOR_BYTES as rlim_t
            )
        );
        // Python and WASM keep the requested limit: their virtual
        // footprints fit it.
        assert_eq!(
            get(&resource_limit_values_for_runtime(&limits, SeccompProfile::Python).unwrap()),
            (128 * 1024 * 1024, 128 * 1024 * 1024)
        );
        assert_eq!(
            get(&resource_limit_values_for_runtime(&limits, SeccompProfile::Wasm).unwrap()),
            (128 * 1024 * 1024, 128 * 1024 * 1024)
        );
    }

    #[test]
    fn mount_namespace_rejects_missing_sources_before_kernel_mutation() {
        assert!(prepare_mount_namespace(
            Path::new("/definitely/missing/workspace"),
            Path::new("/definitely/missing/runtime"),
        )
        .is_err());
    }

    #[test]
    fn supervisor_mounts_reject_missing_sources_before_kernel_mutation() {
        assert!(prepare_supervisor_mounts(
            Path::new("/definitely/missing/workspace"),
            Path::new("/definitely/missing/runtime"),
            Path::new("/usr/bin/python3"),
        )
        .is_err());
    }

    #[test]
    fn runtime_path_translation_keeps_in_root_runtimes_and_relocates_others() {
        assert_eq!(
            translate_runtime_path(Path::new("/usr"), Path::new("/usr/bin/python3")),
            std::path::PathBuf::from("/usr/bin/python3")
        );
        assert_eq!(
            translate_runtime_path(
                Path::new("/usr"),
                Path::new("/home/user/target/debug/cortexenv-wasm-helper")
            ),
            std::path::PathBuf::from("/cortexenv-runtime")
        );
    }

    #[test]
    fn invalid_limits_fail_before_namespace_mutation() {
        let mut limits = ResourceLimits::default();
        limits.file_descriptors = 0;
        let error = apply_child_isolation(&limits, ChildIsolationConfig::default())
            .expect_err("invalid limits must fail closed");
        assert!(matches!(error, SandboxError::InvalidRequest(_)));
    }
}
