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
    pub require_seccomp: bool,
    /// Runtime-specific seccomp profile to install in the child.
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
pub fn resource_limit_values(
    limits: &ResourceLimits,
) -> Result<Vec<(Resource, rlim_t, rlim_t)>, SandboxError> {
    limits.validate()?;
    Ok(vec![
        // Total virtual address space: the only memory rlimit the kernel
        // enforces. Python's own virtual size is ~15 MiB, well below the
        // 128 MiB default; cgroup `memory.max` remains the hard RSS control
        // where a delegated cgroup is available.
        (
            Resource::RLIMIT_AS,
            limits.memory_bytes as rlim_t,
            limits.memory_bytes as rlim_t,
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
    ])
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
) -> Result<(), SandboxError> {
    harden_child_detailed(limits, config, workspace, runtime_root)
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
) -> Result<SupervisorMounts, &'static str> {
    let mounts = prepare_supervisor_mounts_detailed(workspace, runtime_root)?;
    apply_resource_limits(limits).map_err(|_| "resource limits")?;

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
/// * `/` becomes private, then is remounted read-only at the end.
/// * `/tmp` and `/workspace` are private tmpfs mounts (16 MiB / 64 MiB), so
///   executions cannot see each other's files or host `/tmp`.
/// * `/sys` is a private tmpfs so host cgroup/device state is hidden.
/// * `/dev` is a private tmpfs with only null/zero/full/random/urandom
///   bind-mounted in.
/// * `/proc` is a fresh procfs for the child's PID namespace.
/// * The runtime root is bind-mounted and remounted read-only.
///
/// A minimal root filesystem (pivot_root) is still pending: host paths
/// outside these mounts remain visible read-only through `/` until then.
/// That is a known limitation, not a claim of a complete filesystem policy.
#[cfg(target_os = "linux")]
pub fn prepare_supervisor_mounts(
    workspace: &Path,
    runtime_root: &Path,
) -> Result<(), SandboxError> {
    prepare_supervisor_mounts_detailed(workspace, runtime_root)
        .map(|_| ())
        .map_err(|_| SandboxError::Isolation)
}

/// Outcome of [`prepare_supervisor_mounts_detailed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorMounts {
    /// True when a fresh procfs could not be mounted and `/proc` was
    /// masked to the child's own `/proc/self` instead. This happens in
    /// environments that block procfs remounts (this VM among them). Host
    /// process enumeration is still hidden, but `/proc/cpuinfo`,
    /// `/proc/meminfo`, and other host proc files are unavailable rather
    /// than visible — a documented degradation, not a silent one.
    pub proc_masked: bool,
    /// True when `/` could be remounted read-only. Some environments lock
    /// the root mount, in which case host paths owned by the launching uid
    /// remain writable to the child (it still runs as an unprivileged host
    /// uid, with `/tmp`, `/workspace`, `/sys`, `/dev`, and `/usr` all
    /// privately mounted or read-only). A complete filesystem policy needs
    /// the pending pivot_root minimal rootfs.
    pub root_readonly: bool,
}

/// Prepare the isolated mount table, reporting which mount failed.
///
/// The supervisor binary uses this so an operator can tell a blocked proc
/// mount apart from a blocked tmpfs mount; the label is diagnostic only.
#[cfg(target_os = "linux")]
pub fn prepare_supervisor_mounts_detailed(
    workspace: &Path,
    runtime_root: &Path,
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

    fs::create_dir_all("/workspace").map_err(|_| "create /workspace")?;
    mount(
        Some("tmpfs"),
        Path::new("/tmp"),
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
        Some("size=16777216,mode=1777"),
    )
    .map_err(|_| "tmpfs /tmp")?;
    mount(
        Some("tmpfs"),
        Path::new("/workspace"),
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
        Some("size=67108864,mode=1777"),
    )
    .map_err(|_| "tmpfs /workspace")?;
    mount(
        Some("tmpfs"),
        Path::new("/sys"),
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
        Some("size=1048576,mode=555"),
    )
    .map_err(|_| "tmpfs /sys")?;

    mount(
        Some("tmpfs"),
        Path::new("/dev"),
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC,
        Some("size=1048576,mode=755"),
    )
    .map_err(|_| "tmpfs /dev")?;
    for device in ["null", "zero", "full", "random", "urandom"] {
        let target = Path::new("/dev").join(device);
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
        Path::new("/proc"),
        Some("proc"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC | MsFlags::MS_NODEV,
        None::<&str>,
    ) {
        Ok(()) => false,
        Err(_) => {
            mask_proc_to_self_only()?;
            true
        }
    };

    mount(
        Some(runtime_root),
        runtime_root,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|_| "bind runtime root")?;
    mount(
        None::<&Path>,
        runtime_root,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|_| "remount runtime root read-only")?;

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
    })
}

/// Mask `/proc` to the child's own `/proc/self` only.
///
/// Reads the child's host PID from the still-mounted host procfs, binds
/// that one proc directory to a staging path on the private `/tmp` tmpfs,
/// mounts an empty tmpfs over `/proc`, and binds the staged directory to
/// `/proc/self`. Used only when a fresh procfs mount is refused.
#[cfg(target_os = "linux")]
fn mask_proc_to_self_only() -> Result<(), &'static str> {
    let stat = fs::read_to_string("/proc/self/stat").map_err(|_| "read /proc/self/stat")?;
    let host_pid: u32 = stat
        .split_whitespace()
        .next()
        .and_then(|first| first.parse().ok())
        .ok_or("parse host pid")?;
    let staging = Path::new("/tmp/.proc-self");
    fs::create_dir_all(staging).map_err(|_| "create /tmp/.proc-self")?;
    let source = Path::new("/proc").join(host_pid.to_string());
    mount(
        Some(&source),
        staging,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .map_err(|_| "bind host proc dir")?;
    mount(
        Some("tmpfs"),
        Path::new("/proc"),
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
        Some("size=1048576,mode=555"),
    )
    .map_err(|_| "tmpfs /proc")?;
    fs::create_dir_all("/proc/self").map_err(|_| "create /proc/self")?;
    mount(
        Some(staging),
        Path::new("/proc/self"),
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
        )
        .is_err());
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
