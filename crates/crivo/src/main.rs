use std::ffi::OsStr;
use std::io::{BufRead, IsTerminal};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, bail};
use crivo::auth;
use crivo::blocklist::{Blocklist, LiveBlocklist};
use crivo::companies::{self, Companies};
use crivo::config::Config;
use crivo::dashboard::{self, Dashboard};
use crivo::lists::Lists;
use crivo::live::Live;
use crivo::server::Server;
use crivo::storage::Logger;
use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let first = std::env::args_os().nth(1);
    if first.as_deref() == Some(OsStr::new("hash-password")) {
        return hash_password_command();
    }
    if running_as_root()? {
        bail!("refusing to run as root; grant CAP_NET_BIND_SERVICE to bind port 53 instead");
    }

    let path = first.map_or_else(|| PathBuf::from("crivo.toml"), PathBuf::from);
    let config = Config::load(&path)?;

    let logger = match &config.database {
        Some(db) => {
            let logger = Logger::start(db, config.retention_days)?;
            info!(database = %db.display(), retention_days = config.retention_days, "query logging on");
            logger
        }
        None => {
            info!("query logging off: no database in the config");
            Logger::disabled()
        }
    };

    // With a database, lists can also be managed from the dashboard and
    // added by URL; without one, only the config's files are used.
    let live = LiveBlocklist::default();
    let lists = match &config.database {
        Some(db) => {
            let lists = Arc::new(Lists::new(
                config.blocklists.clone(),
                config.allowlist.clone(),
                db.clone(),
                live.clone(),
            )?);
            lists.rebuild().await?;
            tokio::spawn(lists.clone().refresh_forever());
            Some(lists)
        }
        None => {
            live.replace(Blocklist::load(&config.blocklists, &config.allowlist)?);
            None
        }
    };
    info!(domains = live.get().len(), "blocklist loaded");

    // Which company is behind a domain: saved DuckDuckGo data if present,
    // refreshed in the background; otherwise the built-in list.
    let company_data = match &lists {
        Some(lists) if config.tracker_companies => {
            let dir = lists.downloads_dir().to_path_buf();
            let live = Live::new(companies::load_saved(&dir));
            tokio::spawn(companies::refresh_forever(live.clone(), dir));
            live
        }
        _ => Live::new(Companies::builtin()),
    };

    let server = Server::bind(&config, live, logger.clone()).await?;
    info!(listen = %server.local_addr()?, upstream = %config.upstream, "crivo is running");

    match (&config.dashboard.password_hash, &lists, &config.database) {
        (Some(hash), Some(lists), Some(db)) => {
            let listen = config.dashboard.listen;
            let listener = TcpListener::bind(listen)
                .await
                .with_context(|| format!("binding the dashboard to {listen}"))?;
            info!("dashboard on http://{}", listener.local_addr()?);
            let state = Dashboard::new(
                db.clone(),
                hash.clone(),
                config.retention_days,
                lists.clone(),
                logger.clone(),
                company_data,
            );
            tokio::spawn(async move {
                if let Err(e) = dashboard::serve(listener, state).await {
                    error!("dashboard stopped: {e}");
                }
            });
        }
        _ => info!("dashboard off: set [dashboard] password_hash (see `crivo hash-password`)"),
    }

    server.run().await;
    Ok(())
}

/// `crivo hash-password`: reads a password (without echo on a terminal) and
/// prints its Argon2 hash for the config file.
fn hash_password_command() -> anyhow::Result<()> {
    let tty = std::io::stdin().is_terminal();
    let password = read_password("Password: ", tty)?;
    if password.chars().count() < 8 {
        bail!("use at least 8 characters");
    }
    if tty && read_password("Repeat: ", tty)? != password {
        bail!("the passwords do not match");
    }
    let hash = auth::hash_password(&password)?;
    if tty {
        eprintln!("\nAdd this to crivo.toml:\n\n[dashboard]\npassword_hash = \"{hash}\"\n");
    } else {
        println!("{hash}");
    }
    Ok(())
}

fn read_password(prompt: &str, tty: bool) -> anyhow::Result<String> {
    if tty {
        eprint!("{prompt}");
        set_echo(false);
    }
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if tty {
        set_echo(true);
        eprintln!();
    }
    read.context("reading the password")?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Turns terminal echo on or off with `stty`, so typed passwords are not
/// shown. Best effort: if `stty` is missing, the password is simply echoed.
fn set_echo(on: bool) {
    let _ = std::process::Command::new("stty")
        .arg(if on { "echo" } else { "-echo" })
        .stdin(std::process::Stdio::inherit())
        .status();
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
