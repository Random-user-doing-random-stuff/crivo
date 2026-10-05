//! Where forwarded queries go: a plain DNS server, or one reached over
//! DNS-over-TLS (RFC 7858).
//!
//! DNS-over-TLS keeps a few connections open and reuses them, because a TLS
//! handshake costs far more than a query. Each connection carries one query
//! at a time, so an answer always belongs to the query just sent.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::server::{read_frame, write_frame};

/// Open connections kept for reuse. They are only opened when needed (a
/// burst of simultaneous queries), and servers close idle ones after a
/// while. In the load test (64 clients), 8 kept p99 near 5 ms because most
/// forwards paid a handshake; 32 keeps it near 1 ms while staying polite to
/// public resolvers. More can be open at once while busy; extras are closed.
/// File descriptors: 32 + the 576 of the server's caps stays under 1,024.
const MAX_IDLE: usize = 32;
/// Idle connections older than this are not reused. A connection can die
/// silently (the router reconnects to the ISP, a NAT forgets it) and would
/// then swallow a query until the upstream timeout.
const MAX_IDLE_AGE: Duration = Duration::from_secs(20);
/// How long a reused connection gets to answer before a new one is tried.
/// Upstreams answer in milliseconds; a silent connection never does.
const REUSE_TIMEOUT: Duration = Duration::from_millis(750);

/// The upstream as written in the config: `1.1.1.1:53` (plain DNS) or
/// `tls://1.1.1.1:853#cloudflare-dns.com` (DNS-over-TLS, with the name the
/// server's certificate must match).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upstream {
    Plain(SocketAddr),
    Tls {
        addr: SocketAddr,
        server_name: String,
    },
}

impl FromStr for Upstream {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        let Some(rest) = s.strip_prefix("tls://") else {
            return Ok(Self::Plain(s.parse().with_context(|| {
                format!("upstream {s:?} is not an address like 1.1.1.1:53")
            })?));
        };
        let Some((addr, name)) = rest.split_once('#') else {
            bail!(
                "a TLS upstream needs the certificate name: tls://1.1.1.1:853#cloudflare-dns.com"
            );
        };
        let addr = addr
            .parse()
            .with_context(|| format!("{addr:?} is not an address like 1.1.1.1:853"))?;
        if ServerName::try_from(name.to_string()).is_err() || name.is_empty() {
            bail!("{name:?} is not a valid server name");
        }
        Ok(Self::Tls {
            addr,
            server_name: name.to_string(),
        })
    }
}

impl fmt::Display for Upstream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plain(addr) => write!(f, "{addr}"),
            Self::Tls { addr, server_name } => write!(f, "tls://{addr}#{server_name}"),
        }
    }
}

impl<'de> Deserialize<'de> for Upstream {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse()
            .map_err(|e: anyhow::Error| serde::de::Error::custom(format!("{e:#}")))
    }
}

/// The upstream, ready to use.
pub enum UpstreamClient {
    Plain(SocketAddr),
    Tls(Arc<TlsUpstream>),
}

impl UpstreamClient {
    /// Certificates are checked against the system's trusted roots.
    pub fn from_config(upstream: &Upstream) -> anyhow::Result<Self> {
        Ok(match upstream {
            Upstream::Plain(addr) => Self::Plain(*addr),
            Upstream::Tls { addr, server_name } => {
                Self::Tls(Arc::new(TlsUpstream::new(*addr, server_name)?))
            }
        })
    }
}

pub struct TlsUpstream {
    addr: SocketAddr,
    name: ServerName<'static>,
    connector: TlsConnector,
    /// Open connections and when each went idle.
    idle: Mutex<Vec<(TlsStream<TcpStream>, Instant)>>,
}

impl TlsUpstream {
    /// Trusts the system's certificate store.
    pub fn new(addr: SocketAddr, server_name: &str) -> anyhow::Result<Self> {
        use rustls_platform_verifier::BuilderVerifierExt;
        crate::install_crypto_provider();
        let config = ClientConfig::builder()
            .with_platform_verifier()
            .context("loading the system's trusted certificates")?
            .with_no_client_auth();
        Self::with_config(addr, server_name, config)
    }

    /// Trusts only `root`; for tests against a self-signed server.
    pub fn with_root(
        addr: SocketAddr,
        server_name: &str,
        root: CertificateDer<'static>,
    ) -> anyhow::Result<Self> {
        crate::install_crypto_provider();
        let mut roots = RootCertStore::empty();
        roots.add(root)?;
        let config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self::with_config(addr, server_name, config)
    }

    fn with_config(
        addr: SocketAddr,
        server_name: &str,
        config: ClientConfig,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            addr,
            name: ServerName::try_from(server_name.to_string())
                .with_context(|| format!("{server_name:?} is not a valid server name"))?,
            connector: TlsConnector::from(Arc::new(config)),
            idle: Mutex::default(),
        })
    }

    /// Sends a query and returns the raw answer, if `accept` approves it
    /// (the caller checks it answers this query). Tries a recent open
    /// connection first, briefly; if that fails or stays silent, uses a new
    /// one. A connection only goes back to the pool after an accepted
    /// answer, so it can never be left one answer behind.
    pub async fn exchange(
        &self,
        query: &[u8],
        accept: impl Fn(&[u8]) -> bool,
    ) -> io::Result<Vec<u8>> {
        if let Some(mut stream) = self.take_idle()
            && let Ok(Ok(answer)) =
                tokio::time::timeout(REUSE_TIMEOUT, round_trip(&mut stream, query)).await
            && accept(&answer)
        {
            self.put_back(stream);
            return Ok(answer);
        }
        let tcp = TcpStream::connect(self.addr).await?;
        let mut stream = self.connector.connect(self.name.clone(), tcp).await?;
        let answer = round_trip(&mut stream, query).await?;
        if !accept(&answer) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "reply does not match the query",
            ));
        }
        self.put_back(stream);
        Ok(answer)
    }

    /// The most recently used idle connection, skipping (and closing) any
    /// that have been idle too long.
    fn take_idle(&self) -> Option<TlsStream<TcpStream>> {
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        idle.retain(|(_, since)| since.elapsed() < MAX_IDLE_AGE);
        idle.pop().map(|(stream, _)| stream)
    }

    fn put_back(&self, stream: TlsStream<TcpStream>) {
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < MAX_IDLE {
            idle.push((stream, Instant::now()));
        }
    }
}

async fn round_trip(stream: &mut TlsStream<TcpStream>, query: &[u8]) -> io::Result<Vec<u8>> {
    write_frame(stream, query).await?;
    read_frame(stream)
        .await?
        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_tls_upstreams() {
        assert_eq!(
            "9.9.9.9:53".parse::<Upstream>().unwrap(),
            Upstream::Plain("9.9.9.9:53".parse().unwrap())
        );
        let tls: Upstream = "tls://1.1.1.1:853#cloudflare-dns.com".parse().unwrap();
        assert_eq!(
            tls,
            Upstream::Tls {
                addr: "1.1.1.1:853".parse().unwrap(),
                server_name: "cloudflare-dns.com".into()
            }
        );
        assert_eq!(tls.to_string(), "tls://1.1.1.1:853#cloudflare-dns.com");
        let v6: Upstream = "tls://[2606:4700:4700::1111]:853#one.one.one.one"
            .parse()
            .unwrap();
        assert!(matches!(v6, Upstream::Tls { .. }));
    }

    #[test]
    fn rejects_bad_upstreams() {
        for bad in [
            "1.1.1.1",
            "dns.example:53",
            "tls://1.1.1.1:853",
            "tls://1.1.1.1:853#",
            "tls://1.1.1.1#cloudflare-dns.com",
            "tls://1.1.1.1:853#bad name!",
        ] {
            assert!(bad.parse::<Upstream>().is_err(), "{bad}");
        }
    }
}
