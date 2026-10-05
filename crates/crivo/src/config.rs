//! The TOML configuration file.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::Deserialize;

use crate::upstream::Upstream;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address and port to answer DNS queries on, over UDP and TCP.
    pub listen: SocketAddr,
    /// DNS server that non-blocked queries are forwarded to.
    /// `1.1.1.1:53` for plain DNS, or `tls://1.1.1.1:853#cloudflare-dns.com`
    /// for DNS-over-TLS (the part after `#` is the certificate's name).
    pub upstream: Upstream,
    /// How long to wait for the upstream before answering SERVFAIL.
    pub upstream_timeout_ms: u64,
    /// Hosts-format files of domains to block. Relative paths are relative
    /// to the config file.
    pub blocklists: Vec<PathBuf>,
    /// Domains (and their subdomains) that are never blocked.
    pub allowlist: Vec<String>,
    /// What a blocked query gets back.
    pub block_response: BlockResponse,
    /// Maximum number of cached answers. 0 disables the cache.
    pub cache_size: usize,
    /// SQLite file for the query log. Relative to the config file. No
    /// database means no logging.
    pub database: Option<PathBuf>,
    /// Days individual queries are kept before being rolled up into daily
    /// counts and deleted.
    pub retention_days: u32,
    /// Download DuckDuckGo's tracker lists to tell which company is behind
    /// a domain. Off: only Crivo's small built-in list is used.
    pub tracker_companies: bool,
    pub dashboard: DashboardConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DashboardConfig {
    /// Address and port of the web dashboard.
    pub listen: SocketAddr,
    /// Argon2 hash of the admin password, from `crivo hash-password`. The
    /// dashboard is off until this is set.
    pub password_hash: Option<String>,
}

impl Default for DashboardConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, 8080)),
            password_hash: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockResponse {
    /// 0.0.0.0 for A queries, :: for AAAA, and no records for other types.
    /// Apps fail fast on these without retrying.
    NullIp,
    /// "This domain does not exist".
    Nxdomain,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, 5300)),
            upstream: Upstream::Plain(SocketAddr::from((Ipv4Addr::new(1, 1, 1, 1), 53))),
            upstream_timeout_ms: 2000,
            blocklists: Vec::new(),
            allowlist: Vec::new(),
            block_response: BlockResponse::NullIp,
            cache_size: 10_000,
            database: None,
            retention_days: 7,
            tracker_companies: true,
            dashboard: DashboardConfig::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config file {}", path.display()))?;
        let mut config =
            Self::parse(&text).with_context(|| format!("in config file {}", path.display()))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        for list in &mut config.blocklists {
            *list = dir.join(&list);
        }
        if let Some(db) = &mut config.database {
            *db = dir.join(&db);
        }
        Ok(config)
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let config: Self = toml::from_str(text)?;
        if !is_local(config.listen.ip()) {
            bail!(
                "refusing to listen on {}: use a loopback or private LAN address, \
                 so Crivo cannot be used as an open resolver",
                config.listen.ip()
            );
        }
        if !is_local(config.dashboard.listen.ip()) {
            bail!(
                "refusing to serve the dashboard on {}: use a loopback or private LAN address",
                config.dashboard.listen.ip()
            );
        }
        if let Some(hash) = &config.dashboard.password_hash {
            crate::auth::check_hash(hash)?;
            if config.database.is_none() {
                bail!("the dashboard needs a database: set `database` in the config");
            }
        }
        if config.upstream_timeout_ms == 0 {
            bail!("upstream_timeout_ms must be greater than 0");
        }
        if config.retention_days == 0 {
            bail!("retention_days must be at least 1");
        }
        Ok(config)
    }

    pub fn upstream_timeout(&self) -> Duration {
        Duration::from_millis(self.upstream_timeout_ms)
    }
}

/// Loopback, private (RFC 1918 / unique local) or link-local. This rejects
/// public addresses and also the unspecified address (`0.0.0.0`, `::`),
/// which would listen on every interface, including public ones.
fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_safe_defaults() {
        let config = Config::parse("").unwrap();
        assert_eq!(config, Config::default());
        assert!(config.listen.ip().is_loopback());
        assert_eq!(config.listen.port(), 5300);
    }

    #[test]
    fn parses_every_field() {
        let config = Config::parse(
            r#"
            listen = "192.168.1.10:53"
            upstream = "9.9.9.9:53"
            upstream_timeout_ms = 500
            "#,
        )
        .unwrap();
        assert_eq!(config.listen, "192.168.1.10:53".parse().unwrap());
        assert_eq!(config.upstream, "9.9.9.9:53".parse().unwrap());
        assert_eq!(config.upstream_timeout(), Duration::from_millis(500));
    }

    #[test]
    fn the_repository_config_and_its_blocklists_load() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crivo.toml");
        let config = Config::load(&path).unwrap();
        let list =
            crate::blocklist::Blocklist::load(&config.blocklists, &config.allowlist).unwrap();
        assert!(!list.is_empty());
    }

    #[test]
    fn the_production_config_is_valid() {
        let config = Config::parse(include_str!("../../../deploy/crivo.toml")).unwrap();
        assert!(
            matches!(config.upstream, Upstream::Tls { .. }),
            "encrypted by default"
        );
        assert_eq!(config.listen.port(), 53);
        assert!(config.database.is_some_and(|d| d.is_absolute()));
        // The unit passes the config as a systemd credential, from another
        // directory, so relative paths would not resolve.
        assert!(config.blocklists.iter().all(|p| p.is_absolute()));
    }

    #[test]
    fn rejects_public_and_wildcard_listen_addresses() {
        for addr in ["8.8.8.8:53", "0.0.0.0:53", "[::]:53", "[2001:db8::1]:53"] {
            let err = Config::parse(&format!("listen = \"{addr}\"")).unwrap_err();
            assert!(
                err.to_string().contains("refusing to listen"),
                "{addr}: {err}"
            );
        }
    }

    #[test]
    fn accepts_lan_listen_addresses() {
        for addr in [
            "10.0.0.2:53",
            "172.16.0.1:53",
            "192.168.0.5:53",
            "[fd00::1]:53",
            "[::1]:5300",
        ] {
            assert!(
                Config::parse(&format!("listen = \"{addr}\"")).is_ok(),
                "{addr}"
            );
        }
    }

    #[test]
    fn parses_blocking_and_cache_fields() {
        let config = Config::parse(
            r#"
            blocklists = ["lists/ads.txt"]
            allowlist = ["safe.example.com"]
            block_response = "nxdomain"
            cache_size = 0
            "#,
        )
        .unwrap();
        assert_eq!(config.blocklists, [PathBuf::from("lists/ads.txt")]);
        assert_eq!(config.allowlist, ["safe.example.com"]);
        assert_eq!(config.block_response, BlockResponse::Nxdomain);
        assert_eq!(config.cache_size, 0);
        assert!(Config::parse("block_response = \"refused\"").is_err());
    }

    #[test]
    fn load_resolves_paths_relative_to_the_config_file() {
        let dir = std::env::temp_dir().join(format!("crivo-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crivo.toml");
        std::fs::write(
            &path,
            "blocklists = [\"ads.txt\", \"/etc/abs.txt\"]\ndatabase = \"data/crivo.db\"",
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            config.blocklists,
            [dir.join("ads.txt"), PathBuf::from("/etc/abs.txt")]
        );
        assert_eq!(config.database, Some(dir.join("data/crivo.db")));
    }

    #[test]
    fn dashboard_section_is_validated() {
        let hash = crate::auth::hash_password("pw").unwrap();
        let ok = format!(
            "database = \"crivo.db\"\n[dashboard]\nlisten = \"192.168.1.2:8080\"\npassword_hash = \"{hash}\""
        );
        let config = Config::parse(&ok).unwrap();
        assert_eq!(
            config.dashboard.password_hash.as_deref(),
            Some(hash.as_str())
        );

        let no_db = format!("[dashboard]\npassword_hash = \"{hash}\"");
        assert!(
            Config::parse(&no_db)
                .unwrap_err()
                .to_string()
                .contains("needs a database")
        );
        let bad_hash = "database = \"x.db\"\n[dashboard]\npassword_hash = \"hunter2\"";
        assert!(Config::parse(bad_hash).is_err());
        let public = "[dashboard]\nlisten = \"0.0.0.0:8080\"";
        assert!(
            Config::parse(public)
                .unwrap_err()
                .to_string()
                .contains("refusing to serve")
        );
        assert_eq!(Config::parse("").unwrap().dashboard.password_hash, None);
    }

    #[test]
    fn rejects_unknown_fields_and_bad_values() {
        assert!(Config::parse("lisen = \"127.0.0.1:53\"").is_err());
        assert!(Config::parse("listen = \"not an address\"").is_err());
        assert!(Config::parse("upstream_timeout_ms = 0").is_err());
        assert!(Config::parse("retention_days = 0").is_err());
    }
}
