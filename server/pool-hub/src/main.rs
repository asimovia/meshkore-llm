//! `hyverk-pool-hub`: the public pool hub (llm.meshkore.com).
//!
//! Environment:
//!
//! - `HYVERK_HUB_BIND`: listen address, default `0.0.0.0:8080`.
//! - `HYVERK_CLIENT_IP_HEADER`: header with the real client address when
//!   behind a proxy (`fly-client-ip` on Fly). Leave unset otherwise.
//! - `HYVERK_CATALOG`, `HYVERK_POOL_*`: see `scripts/POOL.md`.
//! - `HYVERK_API_KEYS_FILE`: front-door keys read from this file and again
//!   whenever it changes, instead of the list compiled in.
//! - `HYVERK_CREDITS_FILE`: where the credits ledger is kept (POOL37);
//!   unset keeps it in memory only.
//! - `HYVERK_PROFILES_FILE`: contributor profiles (POOL77); default
//!   `profiles.json` beside the credits file.
//! - `HYVERK_OPEN_SEATS`: empty seats shown after the contributors (7).
//! - `HYVERK_HUB_DRAIN_SECS`: on SIGTERM, how long the hub keeps answering
//!   the front-door requests it already holds (default 240). The platform's
//!   kill timeout must be longer.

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
    // A wallet's secret has no business on a server (POOL47): refuse to
    // run with one in sight instead of quietly carrying it.
    let key_file = std::env::var("HYVERK_API_KEYS_FILE").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    if let Some(place) = hyverk_pool_hub::credits::secret_in_sight(std::env::vars(), &key_file) {
        return Err(format!("REFUSING TO START: a wallet secret is in the {place}. Only the wallet's public id (mkw_...) belongs here.").into());
    }
    let state = hyverk_pool_hub::start(catalog, PoolConfig::from_env(), shutdown.clone());
    let hub = state.hub.clone();
    let app = hyverk_pool_hub::router(state, true).into_make_service_with_connect_info::<SocketAddr>();

    let listener = tokio::net::TcpListener::bind(bind).await?.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    info!(%bind, "Pool hub listening");

    let drain = std::env::var("HYVERK_HUB_DRAIN_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(240);
    let drain = std::time::Duration::from_secs(drain);
    let stop = shutdown.clone();
    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
        wait_for_signal().await;
        // Refuse new front-door requests, finish the ones accepted, then go.
        hub.begin_drain();
        let held = hub.front_in_flight();
        info!(held, queued = hyverk_pool_hub::front::QUEUE.len(), limit_secs = drain.as_secs(), "Stopping: draining the front door");
        let clean = hyverk_pool_hub::front::drained(&hub, &hyverk_pool_hub::front::QUEUE, drain).await;
        info!(clean, "Front door drained; closing");
        hub.history.flush();
        hub.ledger.flush();
        hyverk_pool_hub::profiles::PROFILES.flush();
        stop.cancel();
    });
    // Node sessions and links are WebSockets that never end on their own:
    // once the door is drained, a few seconds for the rest and out, instead
    // of waiting to be killed.
    let closing = shutdown.clone();
    tokio::select! {
        r = serve => r?,
        _ = async move {
            closing.cancelled().await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        } => {}
    }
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
