// @llm-context: .meshkore/docs/architecture/overview.md

use hyverk_core::config::{load_config, HyverkConfig};
use hyverk_node::run_node;
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .init();

    let config_path = std::env::var("HYVERK_CONFIG").unwrap_or_else(|_| "config.toml".to_string());
    // A missing file means defaults; a file that does not parse is an error,
    // or a typo would silently start the node without pool mode.
    let config = if std::path::Path::new(&config_path).exists() {
        load_config(&config_path)?
    } else {
        info!(path = %config_path, "No config file; using defaults");
        HyverkConfig::default()
    };

    let shutdown = CancellationToken::new();
    let shutdown_sig = shutdown.clone();
    // SIGTERM too: service managers stop the node that way, and a node that
    // dies without unwinding leaves its engines running and holding memory.
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await.ok();
        shutdown_sig.cancel();
    });

    let result = if config.node.pool.enabled {
        hyverk_node::pool::run_pool_node(&config.node, shutdown).await
    } else {
        run_node(&config.node, shutdown).await
    };
    result.map_err(|e| -> Box<dyn std::error::Error> { e })?;
    Ok(())
}
