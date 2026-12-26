//! CortexEnv desktop shell (Tauri 2, Phase 30, TODO 405).
//!
//! The window hosts the existing web UI (`web/dist`, built by
//! `beforeBuildCommand`). The UI talks to the local API exactly as
//! in a browser: the login screen's API base URL points at the
//! local engine (default `http://127.0.0.1:8080`), and the API
//! grants CORS to the Tauri webview origins only.
//!
//! Engine lifecycle commands shell out to the installed
//! `cortexenv` CLI (`cortexenv local start|stop|status`, Phase 27)
//! so pidfile/log/graceful-drain behavior has one implementation.
//! The CLI is resolved from `CORTEXENV_BIN`, then a sibling of the
//! desktop executable (installed layout), then PATH.

use serde::Serialize;
use std::{
    path::PathBuf,
    process::Command,
};

/// Result of one `cortexenv local …` invocation.
#[derive(Debug, Serialize)]
pub struct EngineCommandResult {
    /// Process exit code (`-1` when it could not be spawned).
    pub exit_code: i32,
    /// Combined stdout+stderr, for display in the UI/logs.
    pub output: String,
}

fn cortexenv_bin() -> PathBuf {
    if let Ok(path) = std::env::var("CORTEXENV_BIN") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }
    let name = if cfg!(windows) {
        "cortexenv.exe"
    } else {
        "cortexenv"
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

fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CORTEXENV_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    // Per-user app data: %APPDATA% (Windows), ~/Library/Application
    // Support (macOS), ~/.local/share (Linux). Falls back to the
    // CLI default relative directory when HOME is unset.
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join("CortexEnv");
    }
    if let Ok(home) = std::env::var("HOME") {
        #[cfg(target_os = "macos")]
        return PathBuf::from(home)
            .join("Library/Application Support/CortexEnv");
        #[cfg(not(target_os = "macos"))]
        return PathBuf::from(home).join(".local/share/cortexenv");
    }
    PathBuf::from("cortexenv-data")
}

fn run_local(args: &[&str]) -> EngineCommandResult {
    let mut command = Command::new(cortexenv_bin());
    command.arg("local").args(args).arg("--data-dir").arg(data_dir());
    match command.output() {
        Ok(output) => EngineCommandResult {
            exit_code: output.status.code().unwrap_or(-1),
            output: format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        },
        Err(error) => EngineCommandResult {
            exit_code: -1,
            output: format!(
                "could not run {}: {error} (install the cortexenv CLI next to the app or set CORTEXENV_BIN)",
                cortexenv_bin().display()
            ),
        },
    }
}

/// Start the local engine (detached, waits for /health).
#[tauri::command]
fn engine_start() -> EngineCommandResult {
    run_local(&["start"])
}

/// Stop the local engine (graceful drain).
#[tauri::command]
fn engine_stop() -> EngineCommandResult {
    run_local(&["stop"])
}

/// Local engine status; exit code 0 means running and healthy.
#[tauri::command]
fn engine_status() -> EngineCommandResult {
    run_local(&["status"])
}

/// Build and run the desktop application.
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            engine_start,
            engine_stop,
            engine_status
        ])
        .run(tauri::generate_context!())
        .expect("error while running CortexEnv desktop");
}
