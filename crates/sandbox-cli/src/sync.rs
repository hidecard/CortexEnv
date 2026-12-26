//! Local/remote synchronization (Phase 28, TODO 409).
//!
//! `cortexenv sync push|pull` copies agent sessions between a local
//! data directory and a remote CortexEnv API, preserving session ids
//! and full history:
//!
//! - **push**: every local session the remote does not have is sent
//!   to `POST /v1/agent/sessions/import`. The server forces ownership
//!   to the calling principal and answers 409 for an existing id, so
//!   push never overwrites remote state.
//! - **pull**: every remote session (as visible to the credential)
//!   missing locally is saved into the local store. Existing local
//!   ids are skipped unless `--force` overwrites them.
//!
//! Sync is session-scoped by design: jobs, artifacts, and projects
//! stay on the node that produced them (durable backup/restore covers
//! whole-directory moves). With `CORTEXENV_RESIDENCY=strict`
//! (Phase 29), sync refuses to copy when the remote region
//! (`x-cortexenv-region` on `/health`) differs from the local
//! `CORTEXENV_REGION`. Credentials come from `--api-key` /
//! `CORTEXENV_API_KEY` (sent as `X-API-Key`) or `--token` /
//! `CORTEXENV_TOKEN` (sent as a Bearer token); neither is logged.

use anyhow::{bail, Context, Result};
use sandbox_common::sessions::{AgentSession, FileSessionStore, SessionStore};
use std::{collections::BTreeSet, path::PathBuf, time::Duration};

/// Options shared by the `sync` subcommands.
#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// Local data directory holding the session store.
    pub data_dir: PathBuf,
    /// Remote CortexEnv base URL, e.g. `https://cortex.example.com`.
    pub url: String,
    /// API key sent as `X-API-Key` (flag or `CORTEXENV_API_KEY`).
    pub api_key: Option<String>,
    /// Bearer token (flag or `CORTEXENV_TOKEN`).
    pub token: Option<String>,
}

/// Outcome counts for one sync direction.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncReport {
    /// Sessions copied.
    pub copied: usize,
    /// Sessions skipped because the id already existed.
    pub skipped: usize,
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("could not build HTTP client")
}

fn base_url(options: &SyncOptions) -> String {
    options.url.trim_end_matches('/').to_string()
}

/// Local region name (`CORTEXENV_REGION`, default `local`).
pub fn local_region() -> String {
    std::env::var("CORTEXENV_REGION")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "local".into())
}

/// Whether strict data residency is enforced.
pub fn residency_strict() -> bool {
    std::env::var("CORTEXENV_RESIDENCY")
        .map(|value| value.eq_ignore_ascii_case("strict"))
        .unwrap_or(false)
}

/// Residency decision (Phase 29): strict mode requires the remote
/// to report the same region as local; a missing region header
/// fails closed under strict mode.
pub fn residency_check(local: &str, remote: Option<&str>, strict: bool) -> Result<()> {
    if !strict {
        return Ok(());
    }
    match remote {
        Some(remote) if remote == local => Ok(()),
        Some(remote) => bail!(
            "data residency: remote region '{remote}' differs from local region '{local}'              (CORTEXENV_RESIDENCY=strict); refusing to sync"
        ),
        None => bail!(
            "data residency: remote did not report a region              (CORTEXENV_RESIDENCY=strict); refusing to sync"
        ),
    }
}

/// Enforce residency against the remote `/health` region header
/// before copying anything.
async fn enforce_residency(options: &SyncOptions, client: &reqwest::Client) -> Result<()> {
    if !residency_strict() {
        return Ok(());
    }
    let url = format!("{}/health", base_url(options));
    let response = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("could not reach {url}"))?;
    let remote = response
        .headers()
        .get("x-cortexenv-region")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    residency_check(&local_region(), remote.as_deref(), true)
}

fn authorize(options: &SyncOptions, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    let mut request = request;
    if let Some(api_key) = &options.api_key {
        request = request.header("X-API-Key", api_key);
    }
    if let Some(token) = &options.token {
        request = request.bearer_auth(token);
    }
    request
}

async fn remote_sessions(
    options: &SyncOptions,
    client: &reqwest::Client,
) -> Result<Vec<AgentSession>> {
    let url = format!("{}/v1/agent/sessions", base_url(options));
    let response = authorize(options, client.get(&url))
        .send()
        .await
        .with_context(|| format!("could not reach {url}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        bail!("GET {url} failed with {status}: {body}");
    }
    response
        .json::<Vec<AgentSession>>()
        .await
        .context("remote session list was not valid JSON")
}

/// Push local sessions the remote does not have yet.
pub async fn push(options: &SyncOptions) -> Result<SyncReport> {
    let store = FileSessionStore::open(&options.data_dir)
        .map_err(|error| anyhow::anyhow!("could not open local session store: {error}"))?;
    let local = store.list_for_owner(None);
    let client = client()?;
    enforce_residency(options, &client).await?;
    let remote_ids: BTreeSet<_> = remote_sessions(options, &client)
        .await?
        .into_iter()
        .map(|session| session.id)
        .collect();
    let mut report = SyncReport::default();
    for session in local {
        if remote_ids.contains(&session.id) {
            report.skipped += 1;
            continue;
        }
        let url = format!("{}/v1/agent/sessions/import", base_url(options));
        let response = authorize(options, client.post(&url))
            .json(&session)
            .send()
            .await
            .with_context(|| format!("could not reach {url}"))?;
        match response.status() {
            status if status.is_success() => report.copied += 1,
            reqwest::StatusCode::CONFLICT => report.skipped += 1,
            status => {
                let body = response.text().await.unwrap_or_default();
                bail!(
                    "import of session {} failed with {status}: {body}",
                    session.id
                );
            }
        }
    }
    Ok(report)
}

/// Pull remote sessions missing locally (`force` overwrites local
/// copies of the same id).
pub async fn pull(options: &SyncOptions, force: bool) -> Result<SyncReport> {
    let store = FileSessionStore::open(&options.data_dir)
        .map_err(|error| anyhow::anyhow!("could not open local session store: {error}"))?;
    let client = client()?;
    enforce_residency(options, &client).await?;
    let remote = remote_sessions(options, &client).await?;
    let mut report = SyncReport::default();
    for session in remote {
        if store.get(&session.id).is_some() && !force {
            report.skipped += 1;
            continue;
        }
        store
            .save(&session)
            .map_err(|error| anyhow::anyhow!("could not save session {}: {error}", session.id))?;
        report.copied += 1;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cortexenv-sync-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Minimal stub CortexEnv API: GET list returns the stored
    /// sessions; POST import stores and returns 201 (409 on dup id).
    fn stub_server() -> (String, Arc<Mutex<Vec<AgentSession>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let sessions: Arc<Mutex<Vec<AgentSession>>> = Arc::new(Mutex::new(Vec::new()));
        let shared = sessions.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut raw = Vec::new();
                let mut buffer = [0u8; 8192];
                // Read headers, then the Content-Length body.
                let mut header_end = None;
                let mut content_length = 0usize;
                loop {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buffer[..read]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&raw[..pos]).to_lowercase();
                            for line in head.lines() {
                                if let Some(value) = line.strip_prefix("content-length:") {
                                    content_length = value.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw.len() >= end + content_length {
                            break;
                        }
                    }
                }
                let head = String::from_utf8_lossy(&raw).to_string();
                let is_import = head.starts_with("POST /v1/agent/sessions/import");
                let (status, body) = if is_import {
                    let end = header_end.unwrap_or(raw.len());
                    let session: AgentSession =
                        serde_json::from_slice(&raw[end..]).expect("import body");
                    let mut guard = shared.lock().unwrap();
                    if guard.iter().any(|s| s.id == session.id) {
                        (409, "session already exists".to_string())
                    } else {
                        guard.push(session.clone());
                        (201, serde_json::to_string(&session).unwrap())
                    }
                } else {
                    let guard = shared.lock().unwrap();
                    (200, serde_json::to_string(&*guard).unwrap())
                };
                let response = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{addr}"), sessions)
    }

    fn options(data_dir: PathBuf, url: String) -> SyncOptions {
        SyncOptions {
            data_dir,
            url,
            api_key: None,
            token: None,
        }
    }

    #[tokio::test]
    async fn push_then_pull_round_trip_is_idempotent() {
        let (url, remote) = stub_server();
        let source = temp_dir("source");
        let store = FileSessionStore::open(&source).unwrap();
        let session = AgentSession::new(None, "Local chat".to_string());
        store.create(session.clone()).unwrap();
        drop(store);

        let report = push(&options(source.clone(), url.clone())).await.unwrap();
        assert_eq!(
            report,
            SyncReport {
                copied: 1,
                skipped: 0
            }
        );
        assert_eq!(remote.lock().unwrap().len(), 1);
        // Second push copies nothing.
        let report = push(&options(source.clone(), url.clone())).await.unwrap();
        assert_eq!(
            report,
            SyncReport {
                copied: 0,
                skipped: 1
            }
        );

        // Pull into a fresh data dir, then pull again (skip).
        let target = temp_dir("target");
        let report = pull(&options(target.clone(), url.clone()), false)
            .await
            .unwrap();
        assert_eq!(report.copied, 1);
        let store = FileSessionStore::open(&target).unwrap();
        let pulled = store.get(&session.id).expect("pulled session");
        assert_eq!(pulled.title, "Local chat");
        drop(store);
        let report = pull(&options(target.clone(), url), false).await.unwrap();
        assert_eq!(
            report,
            SyncReport {
                copied: 0,
                skipped: 1
            }
        );
        let _ = std::fs::remove_dir_all(&source);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn residency_check_enforces_strict_region_match() {
        assert!(residency_check("ap-1", Some("ap-1"), true).is_ok());
        assert!(residency_check("ap-1", Some("eu-1"), true).is_err());
        assert!(residency_check("ap-1", None, true).is_err());
        assert!(residency_check("ap-1", Some("eu-1"), false).is_ok());
        assert!(residency_check("ap-1", None, false).is_ok());
    }

    #[tokio::test]
    async fn pull_force_overwrites_local_copy() {
        let (url, remote) = stub_server();
        let mut session = AgentSession::new(None, "Remote title".to_string());
        remote.lock().unwrap().push(session.clone());
        let target = temp_dir("force");
        let store = FileSessionStore::open(&target).unwrap();
        session.title = "Stale local title".to_string();
        store.create(session.clone()).unwrap();
        drop(store);

        let report = pull(&options(target.clone(), url.clone()), false)
            .await
            .unwrap();
        assert_eq!(report.skipped, 1);
        let report = pull(&options(target.clone(), url), true).await.unwrap();
        assert_eq!(report.copied, 1);
        let store = FileSessionStore::open(&target).unwrap();
        assert_eq!(store.get(&session.id).unwrap().title, "Remote title");
        let _ = std::fs::remove_dir_all(&target);
    }
}
