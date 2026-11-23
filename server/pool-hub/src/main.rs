//! `hyverk-pool-hub`: the public pool hub (llm.meshkore.com).
//!
//! Environment:
//!
//! - `HYVERK_HUB_BIND`: listen address, default `0.0.0.0:8080`.
//! - `HYVERK_CLIENT_IP_HEADER`: header with the real client address when
//!   behind a proxy (`fly-client-ip` on Fly). Leave unset otherwise.
//! - `HYVERK_CATALOG`, `HYVERK_POOL_*`: see `scripts/POOL.md`.

use axum::serve::ListenerExt;
use hyverk_pool_hub::hub::PoolConfig;
use std::net::SocketAddr;
use tokio_util::sync::CancellationToken;
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let bind: SocketAddr = std::env::var("HYVERK_HUB_BIND").unwrap_or_else(|_| "0.0.0.0:8080".into()).parse()?;
    let ip_header = std::env::var("HYVERK_CLIENT_IP_HEADER")
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| axum::http::HeaderName::try_from(h.to_ascii_lowercase()))
        .transpose()?;
    hyverk_pool_hub::api::set_client_ip_header(ip_header);

    let catalog = hyverk_pool_hub::load_catalog()?;
    info!(models = ?catalog.ranked().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), "Catalog loaded");
    if let Err(e) = catalog.check_sources() {
        tracing::error!(%e, "Catalog breaks the mirror-first rule; nodes may not reach the model");
    }

    let shutdown = CancellationToken::new();
    let state = hyverk_pool_hub::start(catalog, PoolConfig::from_env(), shutdown.clone());
    let app = hyverk_pool_hub::router(state, true).into_make_service_with_connect_info::<SocketAddr>();

    let listener = tokio::net::TcpListener::bind(bind).await?.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    info!(%bind, "Pool hub listening");

    let stop = shutdown.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            wait_for_signal().await;
            stop.cancel();
        })
        .await?;
    Ok(())
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
