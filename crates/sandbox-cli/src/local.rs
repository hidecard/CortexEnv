//! Local engine lifecycle (Phase 27, TODO 406): start, stop, status, and
//! restart for a local `cortexenv-server` process.
//!
//! The server runs detached with its stdout/stderr appended to
//! `<data-dir>/server.log`; `<data-dir>/cortexenv-server.pid` records the
//! pid and bind address. Configuration comes from the operator's
//! environment exactly as when running the server directly
//! (`CORTEXENV_API_KEY`, `CORTEXENV_JWT_SECRET`, …) — this module only
//! sets `CORTEXENV_BIND` and `CORTEXENV_DATA_DIR` for the child and never
//! invents credentials. `stop` sends SIGTERM on Unix so the server's
//! graceful drain runs; on Windows it asks `taskkill` to terminate the
//! process tree.

use anyhow::{Context, Result};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Options shared by the `local` subcommands.
#[derive(Debug, Clone)]
pub struct LocalOptions {
    /// Data directory holding the pidfile, log, and durable job data.
    pub data_dir: PathBuf,
    /// Bind address for `start` (ignored by stop/status, which read the
    /// pidfile).
    pub bind: String,
    /// Explicit server binary path; resolved when `None`.
    pub server_bin: Option<PathBuf>,
}

const PID_FILE: &str = "cortexenv-server.pid";
const LOG_FILE: &str = "server.log";

#[derive(Debug, Clone, PartialEq, Eq)]
struct PidRecord {
    pid: u32,
    bind: String,
}

fn pid_path(data_dir: &Path) -> PathBuf {
    data_dir.join(PID_FILE)
}

fn write_pid_record(data_dir: &Path, record: &PidRecord) -> Result<()> {
    fs::write(
        pid_path(data_dir),
        format!("{}\n{}\n", record.pid, record.bind),
    )
    .with_context(|| format!("write {}", pid_path(data_dir).display()))
}

fn read_pid_record(data_dir: &Path) -> Option<PidRecord> {
    let text = fs::read_to_string(pid_path(data_dir)).ok()?;
    let mut lines = text.lines();
    let pid: u32 = lines.next()?.trim().parse().ok()?;
    let bind = lines.next().unwrap_or("127.0.0.1:8080").trim().to_string();
    Some(PidRecord { pid, bind })
}

/// Resolve the `cortexenv-server` binary: explicit flag, then
/// `CORTEXENV_SERVER_BIN`, then a sibling of the current executable
/// (the installed layout), then the bare name for PATH lookup.
fn resolve_server_bin(explicit: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    if let Ok(path) = std::env::var("CORTEXENV_SERVER_BIN") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    let name = if cfg!(windows) {
        "cortexenv-server.exe"
    } else {
        "cortexenv-server"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(name);
            if sibling.exists() {
                return sibling;
            }
        }
    }
    PathBuf::from(name)
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // Signal 0 probes existence without delivering a signal. EPERM also
    // means the process exists (owned by someone else).
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

#[cfg(not(any(unix, windows)))]
fn pid_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn terminate(pid: u32) -> Result<()> {
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc != 0 {
        anyhow::bail!(
            "could not SIGTERM pid {pid}: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

#[cfg(windows)]
fn terminate(pid: u32) -> Result<()> {
    let status = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T"])
        .status()
        .context("run taskkill")?;
    if !status.success() {
        anyhow::bail!("taskkill failed for pid {pid}");
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn terminate(_pid: u32) -> Result<()> {
    anyhow::bail!("local stop is not supported on this platform")
}

/// Minimal HTTP/1.0 health probe (no HTTP client dependency in the CLI).
fn health_ok(bind: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(bind) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(format!("GET /health HTTP/1.0\r\nHost: {bind}\r\n\r\n").as_bytes())
        .is_err()
    {
        return false;
    }
    let mut response = String::new();
    if stream.read_to_string(&mut response).is_err() {
        return false;
    }
    response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200")
}

/// Start the local server detached and wait for `/health`.
pub fn start(options: &LocalOptions) -> Result<()> {
    fs::create_dir_all(&options.data_dir)
        .with_context(|| format!("create {}", options.data_dir.display()))?;
    if let Some(record) = read_pid_record(&options.data_dir) {
        if pid_alive(record.pid) {
            anyhow::bail!(
                "local engine already running (pid {}, bind {}); run `cortexenv local stop` first",
                record.pid,
                record.bind
            );
        }
        // Stale pidfile from a crashed/killed server: replace it.
        let _ = fs::remove_file(pid_path(&options.data_dir));
    }
    let data_dir = fs::canonicalize(&options.data_dir).unwrap_or_else(|_| options.data_dir.clone());
    let server_bin = resolve_server_bin(options.server_bin.as_deref());
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join(LOG_FILE))
        .with_context(|| format!("open {}", data_dir.join(LOG_FILE).display()))?;
    let log_err = log.try_clone().context("clone log file handle")?;

    let mut command = Command::new(&server_bin);
    command
        .env("CORTEXENV_BIND", &options.bind)
        .env("CORTEXENV_DATA_DIR", &data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        // Detach from the terminal session so closing the shell does
        // not SIGHUP the server.
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().with_context(|| {
        format!(
            "start {} (set --server-bin or CORTEXENV_SERVER_BIN if it lives elsewhere)",
            server_bin.display()
        )
    })?;
    let record = PidRecord {
        pid: child.id(),
        bind: options.bind.clone(),
    };
    write_pid_record(&data_dir, &record)?;

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if health_ok(&options.bind) {
            println!(
                "local engine started (pid {}, http://{}, data dir {}, log {})",
                record.pid,
                options.bind,
                data_dir.display(),
                data_dir.join(LOG_FILE).display()
            );
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = fs::remove_file(pid_path(&data_dir));
            anyhow::bail!(
                "local engine exited during startup ({status}); see {}",
                data_dir.join(LOG_FILE).display()
            );
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "local engine (pid {}) did not answer /health on {} within 15s; see {}",
                record.pid,
                options.bind,
                data_dir.join(LOG_FILE).display()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Stop the local server (SIGTERM → graceful drain) and wait for exit.
pub fn stop(options: &LocalOptions, timeout_secs: u64) -> Result<()> {
    let Some(record) = read_pid_record(&options.data_dir) else {
        println!("local engine is not running (no pidfile)");
        return Ok(());
    };
    if !pid_alive(record.pid) {
        let _ = fs::remove_file(pid_path(&options.data_dir));
        println!(
            "local engine is not running (stale pidfile for pid {} removed)",
            record.pid
        );
        return Ok(());
    }
    terminate(record.pid)?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while pid_alive(record.pid) {
        if Instant::now() >= deadline {
            anyhow::bail!(
                "local engine (pid {}) still running after {timeout_secs}s; \
                 it may be draining jobs (CORTEXENV_SHUTDOWN_GRACE_SECS) — check {}",
                record.pid,
                options.data_dir.join(LOG_FILE).display()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = fs::remove_file(pid_path(&options.data_dir));
    println!("local engine stopped (pid {})", record.pid);
    Ok(())
}

/// Report whether the local server is running and healthy. Errors
/// (non-zero exit) when it is not, for scripting.
pub fn status(options: &LocalOptions) -> Result<()> {
    let Some(record) = read_pid_record(&options.data_dir) else {
        anyhow::bail!("local engine is not running (no pidfile)");
    };
    if !pid_alive(record.pid) {
        anyhow::bail!(
            "local engine is not running (stale pidfile for pid {})",
            record.pid
        );
    }
    if health_ok(&record.bind) {
        println!(
            "local engine running (pid {}, http://{}, health OK)",
            record.pid, record.bind
        );
        Ok(())
    } else {
        anyhow::bail!(
            "local engine process {} is alive but /health on {} does not answer",
            record.pid,
            record.bind
        )
    }
}

/// Stop (if running) then start.
pub fn restart(options: &LocalOptions, timeout_secs: u64) -> Result<()> {
    stop(options, timeout_secs)?;
    start(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cortexenv-local-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pid_record_roundtrips() {
        let dir = temp_dir("roundtrip");
        let record = PidRecord {
            pid: 4242,
            bind: "127.0.0.1:18080".into(),
        };
        write_pid_record(&dir, &record).unwrap();
        assert_eq!(read_pid_record(&dir), Some(record));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_garbage_pidfile_reads_as_none() {
        let dir = temp_dir("garbage");
        assert_eq!(read_pid_record(&dir), None);
        fs::write(pid_path(&dir), "not-a-pid\n").unwrap();
        assert_eq!(read_pid_record(&dir), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_and_stop_handle_not_running() {
        let dir = temp_dir("not-running");
        let options = LocalOptions {
            data_dir: dir.clone(),
            bind: "127.0.0.1:18081".into(),
            server_bin: None,
        };
        assert!(status(&options).is_err());
        stop(&options, 1).unwrap();
        // Stale pidfile (pid 1 is init on Unix and always alive, so use
        // an implausibly large pid that cannot exist).
        write_pid_record(
            &dir,
            &PidRecord {
                pid: 4_000_000_000,
                bind: "127.0.0.1:18081".into(),
            },
        )
        .unwrap();
        assert!(status(&options).is_err());
        stop(&options, 1).unwrap();
        assert_eq!(read_pid_record(&dir), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_server_bin_wins_resolution() {
        let explicit = PathBuf::from("/opt/cortexenv/cortexenv-server");
        assert_eq!(resolve_server_bin(Some(&explicit)), explicit);
    }

    #[test]
    fn own_pid_is_alive() {
        assert!(pid_alive(std::process::id()));
    }
}
