//! Hub of the Hyverk LLM pool.
//!
//! One process holds the pool: node sessions, placement, the link relay
//! that carries model traffic between nodes, live statistics and the public
//! site. State is in memory, so a deployment runs exactly one hub.
//!
//! The legacy coordinator mounts [`router`] without the site for local
//! clusters; the `hyverk-pool-hub` binary serves it with the site and
//! nothing else.

pub mod agent;
pub mod api;
pub mod balance;
pub mod credits;
pub mod demo;
pub mod download;
pub mod front;
pub mod history;
pub mod hub;
pub mod linkbook;
pub mod metrics;
pub mod profiles;
pub mod relay;
pub mod i18n;
pub mod site;

use axum::Router;
use hub::{PoolConfig, PoolHub};
use hyverk_pool::catalog::Catalog;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const TICK_EVERY: Duration = Duration::from_secs(15);
/// Dashboard refresh. Serialized once per interval however many viewers.
const FEED_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct AppState {
    pub hub: Arc<PoolHub>,
    pub relay: Arc<relay::Relay>,
    pub feed: watch::Receiver<Arc<str>>,
}

/// Build the hub and start its background tasks.
pub fn start(catalog: Catalog, cfg: PoolConfig, shutdown: CancellationToken) -> AppState {
    let hub = Arc::new(PoolHub::new(catalog, cfg));
    let relay = hub.relay.clone();
    let (feed_tx, feed) = watch::channel::<Arc<str>>(snapshot(&hub));
    front::QUEUE.set_uncapped(front::KEYS.internal_holders());
    hub.ledger.set_key_wallets(front::KEYS.wallets());
    hub.ledger.set_overdraft(front::KEYS.overdraft());

    agent::spawn_heartbeat(hub.clone(), shutdown.clone());

    let (h, r) = (hub.clone(), relay.clone());
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(TICK_EVERY);
        let mut feed = tokio::time::interval(FEED_EVERY);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tick.tick() => {
                    h.set_demand(front::QUEUE.len());
                    h.tick();
                    r.sweep();
                    front::KEYS.refresh();
                    front::QUEUE.set_uncapped(front::KEYS.internal_holders());
                    h.ledger.set_key_wallets(front::KEYS.wallets());
                    h.ledger.set_overdraft(front::KEYS.overdraft());
                    h.ledger.flush();
                    profiles::PROFILES.flush();
                    h.flush_links();
                    h.history.flush();
                }
                _ = feed.tick() => {
                    h.sample_history(front::QUEUE.len());
                    feed_tx.send_replace(snapshot(&h));
                }
            }
        }
    });
    AppState { hub, relay, feed }
}

fn snapshot(hub: &PoolHub) -> Arc<str> {
    serde_json::to_string(&hub.stats()).unwrap_or_else(|_| "{}".into()).into()
}

pub fn router(state: AppState, with_site: bool) -> Router {
    let mut r = api::router();
    if with_site {
        r = r.merge(site::router());
    }
    r.with_state(state)
}

/// Catalog from `HYVERK_CATALOG` when set, the built-in one otherwise.
pub fn load_catalog() -> Result<Catalog, Box<dyn std::error::Error + Send + Sync>> {
    match std::env::var("HYVERK_CATALOG") {
        Ok(path) if !path.is_empty() => Ok(Catalog::parse(&std::fs::read_to_string(&path)?)?),
        _ => Ok(Catalog::builtin()),
    }
}
