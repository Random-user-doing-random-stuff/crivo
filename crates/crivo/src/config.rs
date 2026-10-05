//! The TOML configuration file.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address and port to answer DNS queries on, over UDP and TCP.
    pub listen: SocketAddr,
    /// DNS server that non-blocked queries are forwarded to.
    pub upstream: SocketAddr,
    /// How long to wait for the upstream before answering SERVFAIL.
    pub upstream_timeout_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, 5300)),
            upstream: SocketAddr::from((Ipv4Addr::new(1, 1, 1, 1), 53)),
            upstream_timeout_ms: 2000,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config file {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in config file {}", path.display()))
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
        if config.upstream_timeout_ms == 0 {
            bail!("upstream_timeout_ms must be greater than 0");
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
    fn the_repository_config_is_valid() {
        let text = include_str!("../../../crivo.toml");
        assert!(Config::parse(text).is_ok());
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
    fn rejects_unknown_fields_and_bad_values() {
        assert!(Config::parse("lisen = \"127.0.0.1:53\"").is_err());
        assert!(Config::parse("listen = \"not an address\"").is_err());
        assert!(Config::parse("upstream_timeout_ms = 0").is_err());
    }
}
