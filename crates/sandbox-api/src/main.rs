//! Standalone CortexEnv HTTP server.
use anyhow::Result;
use sandbox_api::{observability::init_logging, server};
use sandbox_runtime::Runtime;
use std::{net::SocketAddr, sync::Arc, time::Duration};
#[tokio::main]
async fn main() -> Result<()> {
    let started = std::time::Instant::now();
    init_logging();
    let address: SocketAddr = std::env::var("CORTEXENV_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(%address, "CortexEnv API server listening");
    let (app, state) = server(Arc::new(Runtime::default()));
    let cold_start_ms = started.elapsed().as_millis() as u64;
    state.metrics.set_cold_start_ms(cold_start_ms);
    tracing::info!(cold_start_ms, "CortexEnv API router ready");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    // Graceful draining: stop accepting new jobs, let queued and in-flight
    // jobs finish (up to the grace period), then exit.
    let grace = std::env::var("CORTEXENV_SHUTDOWN_GRACE_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(30);
    let drained = state.shutdown(Duration::from_secs(grace)).await;
    tracing::info!(drained, "CortexEnv API server shut down");
    // Flush pending OTel spans/metrics before the process exits.
    sandbox_api::otel::shutdown();
    Ok(())
}
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler must install");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        tracing::info!("shutdown signal received");
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutdown signal received");
    }
}
