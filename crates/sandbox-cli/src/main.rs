//! Local CLI for smoke-testing execution and managing durable job data.

mod cache;
mod local;
mod sync;
mod worker;
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use sandbox_agent::{
    config::ModelConfig, llm::OpenAiCompatibleClient, react::ReActAgent, sessions::run_in_session,
    RuntimeTool,
};
use sandbox_api::audit::AuditLog;
use sandbox_api::durable::{backup_data_dir, restore_data_dir, JobStore};
use sandbox_common::sessions::{AgentSession, FileSessionStore, SessionStore};
use sandbox_common::{ExecutionRequest, Language, NetworkPolicy, ResourceLimits};
use sandbox_runtime::Runtime;
use std::{fs, path::PathBuf, sync::Arc};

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
    /// Stateful agent sessions (Phase 14): create, list, show, run, delete.
    Agent {
        #[command(subcommand)]
        command: AgentCommands,
    },
    /// Local engine lifecycle (Phase 27): start, stop, status, restart
    /// a local cortexenv-server process.
    Local {
        #[command(subcommand)]
        command: LocalCommands,
    },
    /// Offline package/model cache (Phase 28): content-addressed
    /// store for wheels, model weights, and other blobs.
    Cache {
        #[command(subcommand)]
        command: CacheCommands,
    },
    /// Local/remote synchronization (Phase 28): copy agent sessions
    /// between a local data directory and a remote CortexEnv API.
    Sync {
        #[command(subcommand)]
        command: SyncCommands,
    },
    /// Multi-node worker (Phase 29): claim and execute queued jobs
    /// from a shared data directory. Run any number concurrently;
    /// exactly one worker wins each job.
    Worker {
        /// Shared data directory.
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
        /// Worker id (default: CORTEXENV_WORKER_ID or hostname-pid).
        #[arg(long)]
        id: Option<String>,
        /// Drain currently queued jobs, then exit.
        #[arg(long, default_value_t = false)]
        once: bool,
        /// Idle poll interval in milliseconds.
        #[arg(long, default_value_t = 250)]
        poll_ms: u64,
        /// Jobs executed concurrently by this worker.
        #[arg(long, default_value_t = 1)]
        concurrency: usize,
        /// Redis queue URL (Phase 30): claim via Redis instead of
        /// claim files (default: CORTEXENV_REDIS_URL).
        #[arg(long)]
        redis_url: Option<String>,
    },
    /// Autoscaling worker pool (Phase 29): scale worker child
    /// processes by queued-job depth between --min and --max.
    WorkerPool {
        /// Shared data directory.
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
        /// Minimum worker processes.
        #[arg(long, default_value_t = 1)]
        min: usize,
        /// Maximum worker processes.
        #[arg(long, default_value_t = 4)]
        max: usize,
        /// Queued jobs that justify one more worker.
        #[arg(long, default_value_t = 2)]
        jobs_per_worker: usize,
        /// Reconcile interval in milliseconds.
        #[arg(long, default_value_t = 500)]
        poll_ms: u64,
        /// Consecutive low ticks before scaling down.
        #[arg(long, default_value_t = 10)]
        scale_down_ticks: u32,
        /// Concurrency passed to each worker child.
        #[arg(long, default_value_t = 1)]
        concurrency: usize,
        /// Redis queue URL (Phase 30): depth + child claims via
        /// Redis (default: CORTEXENV_REDIS_URL).
        #[arg(long)]
        redis_url: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum CacheCommands {
    /// Add a file to the cache (identical content stored once).
    Add {
        /// File to cache.
        file: PathBuf,
        /// Entry name (default: the file name).
        #[arg(long)]
        name: Option<String>,
        /// Entry kind: wheel, model, or file.
        #[arg(long, default_value = "file")]
        kind: String,
        /// Cache directory (default: CORTEXENV_CACHE_DIR or
        /// <data-dir>/cache).
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        /// Data directory (for the default cache location).
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
    },
    /// List cache entries.
    List {
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
    },
    /// Rehash every object; non-zero exit when anything is
    /// missing or corrupt.
    Verify {
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
    },
    /// Evict oldest entries until the cache fits --max-bytes.
    Prune {
        /// Byte budget for referenced objects.
        #[arg(long)]
        max_bytes: u64,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
    },
    /// Print the object path for an entry (for scripts).
    Path {
        /// Entry name.
        name: String,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
    },
    /// Copy entries into a directory under their names (e.g. a
    /// wheelhouse for an offline image build).
    Export {
        /// Destination directory.
        #[arg(long)]
        out: PathBuf,
        /// Only export this kind (e.g. wheel).
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum SyncCommands {
    /// Push local sessions the remote does not have (never
    /// overwrites remote state).
    Push {
        /// Local data directory holding the session store.
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
        /// Remote CortexEnv base URL.
        #[arg(long)]
        url: String,
        /// API key (default: CORTEXENV_API_KEY), sent as X-API-Key.
        #[arg(long)]
        api_key: Option<String>,
        /// Bearer token (default: CORTEXENV_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// Pull remote sessions missing locally.
    Pull {
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
        #[arg(long)]
        url: String,
        #[arg(long)]
        api_key: Option<String>,
        #[arg(long)]
        token: Option<String>,
        /// Overwrite local copies of the same session id.
        #[arg(long, default_value_t = false)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
enum LocalCommands {
    /// Start the local server detached and wait for /health.
    /// Configuration (API key, JWT secret, …) comes from the
    /// environment, exactly as when running cortexenv-server directly.
    Start {
        /// Data directory (pidfile, server.log, durable job data).
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
        /// Bind address.
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
        /// cortexenv-server binary (default: sibling of this CLI, then PATH).
        #[arg(long)]
        server_bin: Option<PathBuf>,
    },
    /// Stop the local server (SIGTERM; graceful job drain).
    Stop {
        /// Data directory holding the pidfile.
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
        /// Seconds to wait for exit before failing.
        #[arg(long, default_value_t = 40)]
        timeout_secs: u64,
    },
    /// Show whether the local server is running and healthy
    /// (non-zero exit when it is not).
    Status {
        /// Data directory holding the pidfile.
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
    },
    /// Stop (if running) then start the local server.
    Restart {
        /// Data directory (pidfile, server.log, durable job data).
        #[arg(long, default_value = "cortexenv-data")]
        data_dir: PathBuf,
        /// Bind address.
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
        /// cortexenv-server binary (default: sibling of this CLI, then PATH).
        #[arg(long)]
        server_bin: Option<PathBuf>,
        /// Seconds to wait for the old process to exit.
        #[arg(long, default_value_t = 40)]
        timeout_secs: u64,
    },
}

#[derive(Debug, Subcommand)]
enum AgentCommands {
    /// Create a session in a data directory.
    SessionCreate {
        /// Data directory holding the session store.
        #[arg(long)]
        data_dir: PathBuf,
        /// Session title.
        #[arg(long, default_value = "Untitled session")]
        title: String,
    },
    /// List sessions in a data directory (newest first).
    SessionList {
        /// Data directory holding the session store.
        #[arg(long)]
        data_dir: PathBuf,
        /// Maximum sessions to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Show one session (history, steps, totals) as JSON.
    SessionShow {
        /// Data directory holding the session store.
        #[arg(long)]
        data_dir: PathBuf,
        /// Session id.
        session: String,
    },
    /// Run a task in a session, resuming its conversation. The LLM comes
    /// from the environment only (CORTEXENV_LLM_BASE_URL,
    /// CORTEXENV_LLM_API_KEY, CORTEXENV_LLM_MODEL); without it the
    /// command fails closed.
    SessionRun {
        /// Data directory holding the session store.
        #[arg(long)]
        data_dir: PathBuf,
        /// Session id.
        session: String,
        /// Task for this run.
        #[arg(long)]
        task: String,
    },
    /// Delete a session.
    SessionDelete {
        /// Data directory holding the session store.
        #[arg(long)]
        data_dir: PathBuf,
        /// Session id.
        session: String,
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
        Some(Commands::Agent { command }) => agent_command(command).await,
        Some(Commands::Local { command }) => local_command(command),
        Some(Commands::Cache { command }) => cache_command(command),
        Some(Commands::Sync { command }) => sync_command(command).await,
        Some(Commands::Worker {
            data_dir,
            id,
            once,
            poll_ms,
            concurrency,
            redis_url,
        }) => {
            worker::run_worker(worker::WorkerOptions {
                data_dir,
                id: id.unwrap_or_else(worker::default_worker_id),
                once,
                poll_ms,
                concurrency,
                redis_url: redis_url.or_else(sandbox_api::redis_queue::redis_url_from_env),
            })
            .await
        }
        Some(Commands::WorkerPool {
            data_dir,
            min,
            max,
            jobs_per_worker,
            poll_ms,
            scale_down_ticks,
            concurrency,
            redis_url,
        }) => {
            worker::run_pool(worker::PoolOptions {
                data_dir,
                min,
                max,
                jobs_per_worker,
                poll_ms,
                scale_down_ticks,
                concurrency,
                redis_url: redis_url.or_else(sandbox_api::redis_queue::redis_url_from_env),
            })
            .await
        }
        None => {
            let file = args.file.context("a WASM file is required (see --help)")?;
            run_wasm(file, args.timeout_ms).await
        }
    }
}

/// Agent session subcommands (Phase 14).
async fn agent_command(command: AgentCommands) -> Result<()> {
    match command {
        AgentCommands::SessionCreate { data_dir, title } => {
            let store = FileSessionStore::open(&data_dir)
                .with_context(|| "could not open session store")?;
            let session = AgentSession::new(None, title);
            let id = session.id;
            store
                .create(session)
                .with_context(|| "could not create session")?;
            println!("{id}");
            Ok(())
        }
        AgentCommands::SessionList { data_dir, limit } => {
            let store = FileSessionStore::open(&data_dir)
                .with_context(|| "could not open session store")?;
            for session in store.list_for_owner(None).into_iter().take(limit) {
                println!(
                    "{} {:?} {:?} messages={} steps={} updated={}",
                    session.id,
                    session.status,
                    session.title,
                    session.messages.len(),
                    session.steps.len(),
                    session.updated_at,
                );
            }
            Ok(())
        }
        AgentCommands::SessionShow { data_dir, session } => {
            let store = FileSessionStore::open(&data_dir)
                .with_context(|| "could not open session store")?;
            let id = parse_session_id(&session)?;
            let session = store
                .get(&id)
                .with_context(|| format!("session {id} not found"))?;
            println!("{}", serde_json::to_string_pretty(&session)?);
            Ok(())
        }
        AgentCommands::SessionRun {
            data_dir,
            session,
            task,
        } => {
            let store = FileSessionStore::open(&data_dir)
                .with_context(|| "could not open session store")?;
            let id = parse_session_id(&session)?;
            if store.get(&id).is_none() {
                anyhow::bail!("session {id} not found");
            }
            // The LLM is configured from the environment only; a missing
            // key or endpoint fails closed here, never with a default.
            let config = ModelConfig::from_env()
                .with_context(|| "agent LLM is not configured (CORTEXENV_LLM_*)")?;
            let model = OpenAiCompatibleClient::from_config(&config)
                .with_context(|| "agent LLM client could not be built")?;
            let agent = ReActAgent::new(
                model,
                RuntimeTool::new(Arc::new(Runtime::default())),
                sandbox_agent::react::ReActConfig::default(),
            );
            let outcome = run_in_session(&agent, &store, id, &task).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "answer": outcome.answer,
                    "iterations": outcome.iterations,
                    "repairs": outcome.repairs,
                    "model_calls": outcome.model_calls,
                    "tokens_estimated": outcome.tokens_estimated,
                    "partial": outcome.partial,
                    "verdict_verified": outcome.verdict.verified,
                    "verdict_warnings": outcome.verdict.warnings.len(),
                    "requires_user_approval": outcome.verdict.requires_user_approval,
                    "is_final": outcome.is_final(),
                }))?
            );
            Ok(())
        }
        AgentCommands::SessionDelete { data_dir, session } => {
            let store = FileSessionStore::open(&data_dir)
                .with_context(|| "could not open session store")?;
            let id = parse_session_id(&session)?;
            if store.delete(&id) {
                println!("deleted {id}");
                Ok(())
            } else {
                anyhow::bail!("session {id} not found")
            }
        }
    }
}

fn parse_session_id(raw: &str) -> Result<uuid::Uuid> {
    uuid::Uuid::parse_str(raw).with_context(|| format!("invalid session id `{raw}`"))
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
        profile: Default::default(),
    };
    let result = Runtime::default().execute(request).await?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// Local engine lifecycle subcommands (Phase 27).
fn local_command(command: LocalCommands) -> Result<()> {
    match command {
        LocalCommands::Start {
            data_dir,
            bind,
            server_bin,
        } => local::start(&local::LocalOptions {
            data_dir,
            bind,
            server_bin,
        }),
        LocalCommands::Stop {
            data_dir,
            timeout_secs,
        } => local::stop(
            &local::LocalOptions {
                data_dir,
                bind: String::new(),
                server_bin: None,
            },
            timeout_secs,
        ),
        LocalCommands::Status { data_dir } => local::status(&local::LocalOptions {
            data_dir,
            bind: String::new(),
            server_bin: None,
        }),
        LocalCommands::Restart {
            data_dir,
            bind,
            server_bin,
            timeout_secs,
        } => local::restart(
            &local::LocalOptions {
                data_dir,
                bind,
                server_bin,
            },
            timeout_secs,
        ),
    }
}

/// Offline package/model cache subcommands (Phase 28).
fn cache_command(command: CacheCommands) -> Result<()> {
    fn open(cache_dir: Option<PathBuf>, data_dir: PathBuf) -> Result<cache::Cache> {
        cache::Cache::open(cache::resolve_cache_dir(cache_dir, &data_dir))
    }
    match command {
        CacheCommands::Add {
            file,
            name,
            kind,
            cache_dir,
            data_dir,
        } => {
            let cache = open(cache_dir, data_dir)?;
            let entry = cache.add(&file, name, &kind)?;
            println!(
                "{} {} {} bytes sha256={}",
                entry.kind, entry.name, entry.size, entry.sha256
            );
            Ok(())
        }
        CacheCommands::List {
            cache_dir,
            data_dir,
        } => {
            let cache = open(cache_dir, data_dir)?;
            for entry in cache.list()? {
                println!(
                    "{} {} {} bytes sha256={}",
                    entry.kind, entry.name, entry.size, entry.sha256
                );
            }
            Ok(())
        }
        CacheCommands::Verify {
            cache_dir,
            data_dir,
        } => {
            let cache = open(cache_dir, data_dir)?;
            let problems = cache.verify()?;
            if problems.is_empty() {
                println!("cache OK ({} entries)", cache.list()?.len());
                Ok(())
            } else {
                for problem in &problems {
                    println!("{problem}");
                }
                anyhow::bail!("cache verification failed ({} problems)", problems.len())
            }
        }
        CacheCommands::Prune {
            max_bytes,
            cache_dir,
            data_dir,
        } => {
            let cache = open(cache_dir, data_dir)?;
            let evicted = cache.prune(max_bytes)?;
            for name in &evicted {
                println!("evicted {name}");
            }
            println!("pruned {} entries", evicted.len());
            Ok(())
        }
        CacheCommands::Path {
            name,
            cache_dir,
            data_dir,
        } => {
            let cache = open(cache_dir, data_dir)?;
            println!("{}", cache.path(&name)?.display());
            Ok(())
        }
        CacheCommands::Export {
            out,
            kind,
            cache_dir,
            data_dir,
        } => {
            let cache = open(cache_dir, data_dir)?;
            let exported = cache.export(&out, kind.as_deref())?;
            for name in &exported {
                println!("exported {name}");
            }
            println!("exported {} entries to {}", exported.len(), out.display());
            Ok(())
        }
    }
}

/// Local/remote synchronization subcommands (Phase 28).
async fn sync_command(command: SyncCommands) -> Result<()> {
    fn options(
        data_dir: PathBuf,
        url: String,
        api_key: Option<String>,
        token: Option<String>,
    ) -> sync::SyncOptions {
        sync::SyncOptions {
            data_dir,
            url,
            api_key: api_key.or_else(|| std::env::var("CORTEXENV_API_KEY").ok()),
            token: token.or_else(|| std::env::var("CORTEXENV_TOKEN").ok()),
        }
    }
    match command {
        SyncCommands::Push {
            data_dir,
            url,
            api_key,
            token,
        } => {
            let report = sync::push(&options(data_dir, url, api_key, token)).await?;
            println!(
                "pushed {} sessions ({} already on remote)",
                report.copied, report.skipped
            );
            Ok(())
        }
        SyncCommands::Pull {
            data_dir,
            url,
            api_key,
            token,
            force,
        } => {
            let report = sync::pull(&options(data_dir, url, api_key, token), force).await?;
            println!(
                "pulled {} sessions ({} already local)",
                report.copied, report.skipped
            );
            Ok(())
        }
    }
}
