//! Local CLI for smoke-testing execution and managing durable job data.
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use sandbox_api::audit::AuditLog;
use sandbox_api::durable::{backup_data_dir, restore_data_dir, JobStore};
use sandbox_common::{ExecutionRequest, Language, NetworkPolicy, ResourceLimits};
use sandbox_runtime::Runtime;
use std::{fs, path::PathBuf};

#[derive(Debug, Parser)]
#[command(
    name = "cortexenv",
    about = "Run code in the sandbox runtime; manage durable job data"
)]
struct Args {
    /// Hex-encoded WASM file (used when no subcommand is given).
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// Optional timeout in milliseconds.
    #[arg(long, default_value_t = 5_000)]
    timeout_ms: u64,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run a hex-encoded WebAssembly module in the sandbox runtime.
    Run {
        /// Hex-encoded WASM file.
        #[arg(short, long)]
        file: PathBuf,
        /// Optional timeout in milliseconds.
        #[arg(long, default_value_t = 5_000)]
        timeout_ms: u64,
    },
    /// Take a full backup of a data directory (writes backup-<ts>/ under --out).
    Backup {
        /// Data directory to back up.
        #[arg(long)]
        data_dir: PathBuf,
        /// Parent directory that receives the backup.
        #[arg(long)]
        out: PathBuf,
    },
    /// Restore a backup over a data directory (verifies checksums first).
    Restore {
        /// Backup directory (contains manifest.json).
        #[arg(long)]
        backup: PathBuf,
        /// Data directory to restore into.
        #[arg(long)]
        data_dir: PathBuf,
        /// Overwrite a non-empty data directory.
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Migrate a data directory to the current schema (backs up first).
    Migrate {
        /// Data directory to migrate.
        #[arg(long)]
        data_dir: PathBuf,
    },
    /// List jobs in a data directory (newest first).
    Jobs {
        /// Data directory to read.
        #[arg(long)]
        data_dir: PathBuf,
        /// Maximum jobs to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Verify the audit-log hash chain in a data directory (Phase 10).
    AuditVerify {
        /// Data directory to verify.
        #[arg(long)]
        data_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    sandbox_api::observability::init_logging();
    let args = Args::parse();
    match args.command {
        Some(Commands::Run { file, timeout_ms }) => run_wasm(file, timeout_ms).await,
        Some(Commands::Backup { data_dir, out }) => {
            let backup = backup_data_dir(&data_dir, &out).with_context(|| "backup failed")?;
            println!("backup written to {}", backup.display());
            Ok(())
        }
        Some(Commands::Restore {
            backup,
            data_dir,
            force,
        }) => {
            restore_data_dir(&backup, &data_dir, force).with_context(|| "restore failed")?;
            println!("restored {} into {}", backup.display(), data_dir.display());
            Ok(())
        }
        Some(Commands::Migrate { data_dir }) => {
            let store = JobStore::open(&data_dir, 1_000)
                .with_context(|| "could not open data directory")?;
            println!(
                "data directory schema v{} ({} jobs)",
                store.schema_version(),
                store.len()
            );
            Ok(())
        }
        Some(Commands::Jobs { data_dir, limit }) => {
            let store = JobStore::open(&data_dir, 1_000)
                .with_context(|| "could not open data directory")?;
            let (jobs, _) = store.list(None, limit, None);
            for job in jobs {
                println!(
                    "{} {:?} owner={} attempts={} created={}",
                    job.id,
                    job.state,
                    job.owner.as_deref().unwrap_or("-"),
                    job.attempts,
                    job.created_at,
                );
            }
            Ok(())
        }
        Some(Commands::AuditVerify { data_dir }) => {
            let log = AuditLog::open(&data_dir);
            if log.verify() {
                println!("audit chain OK ({} events)", log.len());
                Ok(())
            } else {
                anyhow::bail!("audit chain FAILED in {}", data_dir.display())
            }
        }
        None => {
            let file = args.file.context("a WASM file is required (see --help)")?;
            run_wasm(file, args.timeout_ms).await
        }
    }
}

async fn run_wasm(file: PathBuf, timeout_ms: u64) -> Result<()> {
    let code = fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    let request = ExecutionRequest {
        id: uuid::Uuid::new_v4(),
        language: Language::Wasm,
        code,
        limits: ResourceLimits {
            timeout_ms,
            ..Default::default()
        },
        network: NetworkPolicy::Deny,
        artifacts: Vec::new(),
    };
    let result = Runtime::default().execute(request).await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
