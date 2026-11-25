// @llm-context: .meshkore/docs/architecture/overview.md

use hyverk_core::config::{load_config, HyverkConfig, NodeConfig};
use hyverk_node::pool::cli;
use hyverk_node::run_node;
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .init();

    let mut args = std::env::args().skip(1);
    let node: NodeConfig = match args.next().as_deref() {
        Some("ctl") => return hyverk_node::pool::ctl::ctl(args.collect()).await.map_err(Into::into),
        Some("release") => return hyverk_node::pool::ctl::release_cmd(args.collect()).map_err(Into::into),
        Some("version" | "--version" | "-V") => {
            println!("{}", hyverk_node::VERSION);
            return Ok(());
        }
        Some("pool") => {
            let parsed = cli::parse_args(args)?;
            if parsed.help {
                println!("{}", cli::USAGE);
                return Ok(());
            }
            cli::node_config(&parsed, std::env::var("HYVERK_HUB").ok(), std::env::var("HYVERK_STATE_DIR").ok())?
        }
        Some("-h" | "--help") => {
            println!(
                "Usage: hyverk-node [pool [options] | ctl COMMAND | release COMMAND | version]\n\nWithout arguments, reads HYVERK_CONFIG or ./config.toml.\n\n{}\n\n{}\n\n{}",
                cli::USAGE,
                hyverk_node::pool::ctl::CTL_USAGE,
                hyverk_node::pool::ctl::RELEASE_USAGE
            );
            return Ok(());
        }
        Some(other) => return Err(format!("unknown command {other}; try hyverk-node --help").into()),
        None => {
            let config_path = std::env::var("HYVERK_CONFIG").unwrap_or_else(|_| "config.toml".to_string());
            // A missing file means defaults; a file that does not parse is an
            // error, or a typo would silently start the node without pool mode.
            if std::path::Path::new(&config_path).exists() {
                load_config(&config_path)?.node
            } else {
                info!(path = %config_path, "No config file; using defaults");
                HyverkConfig::default().node
            }
        }
    };

    #[cfg(windows)]
    if node.pool.enabled {
        engines_die_with_us();
    }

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

    let result = if node.pool.enabled {
        hyverk_node::pool::run_pool_node(&node, shutdown).await
    } else {
        run_node(&node, shutdown).await
    };
    result.map_err(|e| -> Box<dyn std::error::Error> { e })?;
    Ok(())
}

/// Put this process in a job that kills every member when its last handle
/// closes, which happens when the node exits for any reason. Windows has no
/// SIGTERM, and a tray app or installer stopping the node with
/// TerminateProcess would otherwise leave the engines running.
#[cfg(windows)]
fn engines_die_with_us() {
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain Win32 calls on a handle created here. The handle is
    // leaked on purpose: closing it is what kills the engines.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            tracing::warn!("CreateJobObject failed; engines may outlive the node");
            return;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 || AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
            tracing::warn!("Job object setup failed; engines may outlive the node");
        }
    }
}
