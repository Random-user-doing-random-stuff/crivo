//! Blocklist sources and the allowlist, as managed from the dashboard.
//!
//! Sources are the hosts files named in the config (read-only here) plus
//! lists added by URL, which are stored in the database and downloaded to
//! files next to it. Any change rebuilds the whole [`Blocklist`] off to the
//! side and swaps it into the running server.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use reqwest::Url;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tracing::{info, warn};

use crate::blocklist::{Blocklist, LiveBlocklist, normalize};
use crate::storage::{self, now_ms};

/// Largest blocklist download accepted. The biggest popular lists are around
/// 30 MB.
const MAX_DOWNLOAD: usize = 64 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// How often URL lists are downloaded again.
const REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// How often to look for lists due for a refresh.
const REFRESH_CHECK: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UrlList {
    pub id: i64,
    pub url: String,
    pub enabled: bool,
    pub domains: i64,
    pub updated_at: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AllowEntry {
    pub domain: String,
    /// Entries from the config file cannot be removed from the dashboard.
    pub from_config: bool,
}

pub struct Lists {
    config_files: Vec<PathBuf>,
    config_allow: Vec<String>,
    db: PathBuf,
    downloads: PathBuf,
    live: LiveBlocklist,
    http: reqwest::Client,
    /// Held for a whole rebuild, so two rebuilds can't overlap and the
    /// slower one can't swap in a list built from older settings.
    rebuilding: tokio::sync::Mutex<()>,
}

impl Lists {
    /// URL lists are downloaded into a `crivo-lists` directory next to the
    /// database.
    pub fn new(
        config_files: Vec<PathBuf>,
        config_allow: Vec<String>,
        db: PathBuf,
        live: LiveBlocklist,
    ) -> anyhow::Result<Self> {
        let downloads = db.parent().unwrap_or(Path::new(".")).join("crivo-lists");
        std::fs::create_dir_all(&downloads)
            .with_context(|| format!("creating {}", downloads.display()))?;
        crate::install_crypto_provider();
        let http = reqwest::Client::builder()
            .timeout(DOWNLOAD_TIMEOUT)
            .user_agent(concat!("crivo/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            config_files,
            config_allow,
            db,
            downloads,
            live,
            http,
            rebuilding: tokio::sync::Mutex::new(()),
        })
    }

    // ponytail: dashboard requests open a short-lived connection and run
    // their small queries on the async thread; move them to spawn_blocking
    // if they ever get slow. Parsing and writing lists, which is slow, runs
    // on blocking threads.
    fn conn(&self) -> anyhow::Result<Connection> {
        storage::open(&self.db)
    }

    fn file_for(&self, id: i64) -> PathBuf {
        self.downloads.join(format!("{id}.txt"))
    }

    /// Re-reads every source and swaps the result into the server. Returns
    /// the number of blocked domains.
    pub async fn rebuild(&self) -> anyhow::Result<usize> {
        let _rebuilding = self.rebuilding.lock().await;
        let mut files = self.config_files.clone();
        let enabled = self.url_lists()?.into_iter().filter(|l| l.enabled);
        // Lists that have never downloaded successfully have no file yet.
        files.extend(enabled.map(|l| self.file_for(l.id)).filter(|p| p.exists()));
        let mut allow = self.config_allow.clone();
        allow.extend(self.allowlist()?.into_iter().map(|e| e.domain));

        let list = tokio::task::spawn_blocking(move || Blocklist::load(&files, &allow)).await??;
        let domains = list.len();
        self.live.replace(list);
        info!(domains, "blocklist rebuilt");
        Ok(domains)
    }

    /// Where downloaded data lives: a `crivo-lists` directory next to the
    /// database.
    pub fn downloads_dir(&self) -> &Path {
        &self.downloads
    }

    /// Domains in the blocklist the server is using right now.
    pub fn blocked_domains(&self) -> usize {
        self.live.get().len()
    }

    pub fn config_files(&self) -> &[PathBuf] {
        &self.config_files
    }

    pub fn url_lists(&self) -> anyhow::Result<Vec<UrlList>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, url, enabled, domains, updated_at, error FROM blocklists ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(UrlList {
                id: r.get(0)?,
                url: r.get(1)?,
                enabled: r.get(2)?,
                domains: r.get(3)?,
                updated_at: r.get(4)?,
                error: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn url_list(&self, id: i64) -> anyhow::Result<UrlList> {
        self.url_lists()?
            .into_iter()
            .find(|l| l.id == id)
            .with_context(|| format!("no blocklist with id {id}"))
    }

    /// Adds a list by URL and downloads it. The list is kept even if the
    /// first download fails, with the error shown, so it can be retried.
    pub async fn add_url(&self, url: &str) -> anyhow::Result<UrlList> {
        let url = Url::parse(url.trim()).context("not a valid URL")?;
        if !matches!(url.scheme(), "http" | "https") {
            bail!("only http and https URLs are supported");
        }
        let id = {
            let conn = self.conn()?;
            let exists = conn
                .query_row(
                    "SELECT 1 FROM blocklists WHERE url = ?1",
                    [url.as_str()],
                    |_| Ok(()),
                )
                .optional()?;
            if exists.is_some() {
                bail!("this list has already been added");
            }
            conn.execute("INSERT INTO blocklists (url) VALUES (?1)", [url.as_str()])?;
            conn.last_insert_rowid()
        };
        if self.download(id, url.as_str()).await.is_ok() {
            self.rebuild().await?;
        }
        self.url_list(id)
    }

    /// Downloads one list again and applies it.
    pub async fn refresh(&self, id: i64) -> anyhow::Result<UrlList> {
        let list = self.url_list(id)?;
        self.download(id, &list.url).await?;
        self.rebuild().await?;
        self.url_list(id)
    }

    /// Downloads every enabled list that has never downloaded or is older
    /// than a day, then rebuilds once if any succeeded. Failures are
    /// recorded on each list and do not stop the others.
    pub async fn refresh_stale(&self) -> anyhow::Result<()> {
        let cutoff = now_ms() - i64::try_from(REFRESH_INTERVAL.as_millis())?;
        let stale = self
            .url_lists()?
            .into_iter()
            .filter(|l| l.enabled && l.updated_at.is_none_or(|t| t < cutoff));
        let mut changed = false;
        for list in stale {
            match self.download(list.id, &list.url).await {
                Ok(()) => changed = true,
                Err(e) => warn!(url = %list.url, "blocklist download failed: {e:#}"),
            }
        }
        if changed {
            self.rebuild().await?;
        }
        Ok(())
    }

    /// Keeps URL lists fresh: checks every hour, starting now.
    pub async fn refresh_forever(self: std::sync::Arc<Self>) {
        loop {
            if let Err(e) = self.refresh_stale().await {
                warn!("blocklist refresh failed: {e:#}");
            }
            tokio::time::sleep(REFRESH_CHECK).await;
        }
    }

    pub async fn set_enabled(&self, id: i64, enabled: bool) -> anyhow::Result<UrlList> {
        let changed = self.conn()?.execute(
            "UPDATE blocklists SET enabled = ?2 WHERE id = ?1",
            params![id, enabled],
        )?;
        if changed == 0 {
            bail!("no blocklist with id {id}");
        }
        self.rebuild().await?;
        self.url_list(id)
    }

    pub async fn remove(&self, id: i64) -> anyhow::Result<()> {
        let changed = self
            .conn()?
            .execute("DELETE FROM blocklists WHERE id = ?1", [id])?;
        if changed == 0 {
            bail!("no blocklist with id {id}");
        }
        let _ = std::fs::remove_file(self.file_for(id));
        self.rebuild().await?;
        Ok(())
    }

    /// Fetches `url` (size-capped), checks it contains domains, and writes
    /// it in place atomically. The outcome is recorded on the list's row.
    async fn download(&self, id: i64, url: &str) -> anyhow::Result<()> {
        let result = self.fetch(url, self.file_for(id)).await;
        let conn = self.conn()?;
        match &result {
            Ok(domains) => {
                conn.execute(
                    "UPDATE blocklists SET domains = ?2, updated_at = ?3, error = NULL WHERE id = ?1",
                    params![id, i64::try_from(*domains)?, now_ms()],
                )?;
                info!(url, domains, "blocklist downloaded");
            }
            Err(e) => {
                conn.execute(
                    "UPDATE blocklists SET error = ?2 WHERE id = ?1",
                    params![id, format!("{e:#}")],
                )?;
            }
        }
        result.map(|_| ())
    }

    /// Downloads the list to `path` and returns how many domains it holds.
    /// The file is only replaced, atomically, if the download is a valid list.
    async fn fetch(&self, url: &str, path: PathBuf) -> anyhow::Result<usize> {
        let mut response = self.http.get(url).send().await?.error_for_status()?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > MAX_DOWNLOAD {
                bail!("list is larger than {} MB", MAX_DOWNLOAD / 1024 / 1024);
            }
            body.extend_from_slice(&chunk);
        }
        // Parsing and writing tens of megabytes takes a while on a Pi; keep it
        // off the async threads that answer DNS.
        tokio::task::spawn_blocking(move || {
            let domains = Blocklist::default().add_hosts(&String::from_utf8_lossy(&body));
            if domains == 0 {
                bail!("no domains found; is this a hosts-format or domain-per-line list?");
            }
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, &body)?;
            std::fs::rename(&tmp, &path)?;
            Ok(domains)
        })
        .await?
    }

    pub fn allowlist(&self) -> anyhow::Result<Vec<AllowEntry>> {
        let mut entries: Vec<AllowEntry> = self
            .config_allow
            .iter()
            .filter_map(|d| normalize(d))
            .map(|domain| AllowEntry {
                domain,
                from_config: true,
            })
            .collect();
        let conn = self.conn()?;
        let mut stmt = conn.prepare("SELECT domain FROM allowlist ORDER BY domain")?;
        for domain in stmt.query_map([], |r| r.get::<_, String>(0))? {
            entries.push(AllowEntry {
                domain: domain?,
                from_config: false,
            });
        }
        Ok(entries)
    }

    pub async fn allow(&self, domain: &str) -> anyhow::Result<String> {
        let domain = normalize(domain.trim()).context("not a valid domain name")?;
        self.conn()?.execute(
            "INSERT OR IGNORE INTO allowlist (domain) VALUES (?1)",
            [&domain],
        )?;
        self.rebuild().await?;
        Ok(domain)
    }

    pub async fn disallow(&self, domain: &str) -> anyhow::Result<()> {
        let domain = normalize(domain).context("not a valid domain name")?;
        if self
            .config_allow
            .iter()
            .filter_map(|d| normalize(d))
            .any(|d| d == domain)
        {
            bail!("{domain} is allowed in the config file; remove it there");
        }
        let changed = self
            .conn()?
            .execute("DELETE FROM allowlist WHERE domain = ?1", [&domain])?;
        if changed == 0 {
            bail!("{domain} is not on the allowlist");
        }
        self.rebuild().await?;
        Ok(())
    }
}
