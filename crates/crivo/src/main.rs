use std::path::PathBuf;

use anyhow::bail;
use crivo::blocklist::Blocklist;
use crivo::config::Config;
use crivo::server::Server;
use crivo::storage::Logger;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    if running_as_root()? {
        bail!("refusing to run as root; grant CAP_NET_BIND_SERVICE to bind port 53 instead");
    }

    let path = std::env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from("crivo.toml"), PathBuf::from);
    let config = Config::load(&path)?;
    let blocklist = Blocklist::load(&config.blocklists, &config.allowlist)?;
    info!(
        domains = blocklist.len(),
        lists = config.blocklists.len(),
        "blocklists loaded"
    );
    let logger = match &config.database {
        Some(path) => {
            let logger = Logger::start(path, config.retention_days)?;
            info!(database = %path.display(), retention_days = config.retention_days, "query logging on");
            logger
        }
        None => {
            info!("query logging off: no database in the config");
            Logger::disabled()
        }
    };
    let server = Server::bind(&config, blocklist, logger).await?;
    info!(listen = %server.local_addr()?, upstream = %config.upstream, "crivo is running");
    server.run().await;
    Ok(())
}

/// The owner of `/proc/self` is the process's effective user.
#[cfg(target_os = "linux")]
fn running_as_root() -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata("/proc/self")?.uid() == 0)
}

#[cfg(not(target_os = "linux"))]
fn running_as_root() -> std::io::Result<bool> {
    Ok(false)
}
