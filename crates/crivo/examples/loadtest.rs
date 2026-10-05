//! Load test: starts a fake upstream and Crivo in this process, fires UDP
//! queries at Crivo from many concurrent clients, and reports throughput and
//! latency with the cache and query logging each on or off, and with a
//! DNS-over-TLS upstream (a local TLS server with a self-signed certificate).
//!
//! Nothing leaves localhost, so this never loads a real resolver.
//!
//!     cargo run --release -p crivo --example loadtest
//!
//! It exits non-zero if logging to SQLite measurably slows answers down or
//! loses any query.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use crivo::blocklist::LiveBlocklist;
use crivo::config::Config;
use crivo::server::Server;
use crivo::storage::Logger;
use crivo::upstream::{TlsUpstream, Upstream, UpstreamClient};
use crivo_proto::{Header, Message, Name, Question, RData, Record, class, rtype};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

/// Total queries; a multiple of `CLIENTS` so every client sends the same number.
const QUERIES: usize = 51_200;
const CLIENTS: usize = 64;
/// Distinct names queried. With the cache on, most queries are repeats.
const NAMES: usize = 1_000;

#[derive(Clone, Copy)]
struct Mode {
    name: &'static str,
    cache: bool,
    logging: bool,
    /// Forward over DNS-over-TLS instead of plain UDP.
    tls: bool,
}

struct Report {
    mode: Mode,
    answered: usize,
    lost: usize,
    qps: f64,
    p50: Duration,
    p99: Duration,
    hit_rate: f64,
    logged: Option<i64>,
    dropped: u64,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (upstream, upstream_queries) = fake_upstream().await?;
    let tls_upstream = fake_tls_upstream(upstream_queries.clone()).await?;
    let modes = [
        Mode {
            name: "cache off, logging off",
            cache: false,
            logging: false,
            tls: false,
        },
        Mode {
            name: "cache off, logging on",
            cache: false,
            logging: true,
            tls: false,
        },
        Mode {
            name: "cache on,  logging off",
            cache: true,
            logging: false,
            tls: false,
        },
        Mode {
            name: "cache on,  logging on",
            cache: true,
            logging: true,
            tls: false,
        },
        Mode {
            name: "DoT, cache off",
            cache: false,
            logging: false,
            tls: true,
        },
        Mode {
            name: "DoT, cache on",
            cache: true,
            logging: false,
            tls: true,
        },
    ];

    // Warm up sockets, allocator and CPU frequency before measuring.
    run(modes[0], upstream, &tls_upstream, &upstream_queries).await?;

    let mut reports = Vec::new();
    for mode in modes {
        reports.push(run(mode, upstream, &tls_upstream, &upstream_queries).await?);
    }

    println!("{QUERIES} UDP queries, {CLIENTS} concurrent clients, {NAMES} distinct names\n");
    println!(
        "{:<24} {:>9} {:>9} {:>9} {:>9} {:>8} {:>9}",
        "mode", "qps", "p50", "p99", "hit rate", "lost", "logged"
    );
    for r in &reports {
        println!(
            "{:<24} {:>9.0} {:>9} {:>9} {:>8.1}% {:>8} {:>9}",
            r.mode.name,
            r.qps,
            micros(r.p50),
            micros(r.p99),
            r.hit_rate * 100.0,
            r.lost,
            r.logged.map_or("-".into(), |n| n.to_string()),
        );
    }
    println!();

    // Logging must not slow the forwarding path, nor lose entries.
    let (off, on) = (&reports[0], &reports[1]);
    let mut problems = Vec::new();
    if on.p50 > off.p50.mul_f64(1.25) + Duration::from_micros(50) {
        problems.push(format!("p50 {} -> {}", micros(off.p50), micros(on.p50)));
    }
    if on.p99 > off.p99.mul_f64(1.5) + Duration::from_micros(200) {
        problems.push(format!("p99 {} -> {}", micros(off.p99), micros(on.p99)));
    }
    for r in reports.iter().filter(|r| r.mode.logging) {
        if r.logged != Some(i64::try_from(r.answered)?) || r.dropped > 0 {
            problems.push(format!(
                "{}: answered {} but logged {:?} (dropped {})",
                r.mode.name, r.answered, r.logged, r.dropped
            ));
        }
    }
    if reports.iter().any(|r| r.lost > 0) {
        problems.push("some queries got no answer".into());
    }
    if !problems.is_empty() {
        println!("LOGGING_LATENCY_REGRESSION");
        bail!("{}", problems.join("; "));
    }
    println!("LOGGING_LATENCY_OK");
    Ok(())
}

async fn run(
    mode: Mode,
    upstream: SocketAddr,
    tls: &(SocketAddr, CertificateDer<'static>),
    upstream_queries: &AtomicUsize,
) -> anyhow::Result<Report> {
    let dir = std::env::temp_dir().join(format!("crivo-loadtest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("crivo.db");
    let logger = if mode.logging {
        Logger::start(&db, 7)?
    } else {
        Logger::disabled()
    };

    let config = Config {
        listen: "127.0.0.1:0".parse()?,
        upstream: Upstream::Plain(upstream),
        cache_size: if mode.cache { 10_000 } else { 0 },
        ..Config::default()
    };
    // With logging on, also attach a live-feed viewer that never reads, the
    // worst case for the dashboard's feed: it must not slow DNS down.
    let _stalled_viewer = mode.logging.then(|| logger.subscribe());
    let upstream_client = if mode.tls {
        UpstreamClient::Tls(Arc::new(TlsUpstream::with_root(
            tls.0,
            "dns.test",
            tls.1.clone(),
        )?))
    } else {
        UpstreamClient::Plain(upstream)
    };
    let server = Server::bind_with_upstream(
        &config,
        LiveBlocklist::default(),
        logger.clone(),
        upstream_client,
    )
    .await?;
    let addr = server.local_addr()?;
    let task = tokio::spawn(server.run());

    let before = upstream_queries.load(Ordering::SeqCst);
    let start = Instant::now();
    let clients: Vec<_> = (0..CLIENTS)
        .map(|c| tokio::spawn(client(addr, c)))
        .collect();
    let mut latencies = Vec::with_capacity(QUERIES);
    let mut lost = 0;
    for c in clients {
        let (l, n) = c.await??;
        latencies.extend(l);
        lost += n;
    }
    let elapsed = start.elapsed();
    let forwarded = upstream_queries.load(Ordering::SeqCst) - before;
    task.abort();

    let answered = latencies.len();
    let logged = if mode.logging {
        Some(wait_for_rows(&db, answered).await?)
    } else {
        None
    };
    let _ = std::fs::remove_dir_all(&dir);

    latencies.sort();
    let pct = |p: usize| {
        latencies
            .get(answered * p / 100)
            .copied()
            .unwrap_or_default()
    };
    Ok(Report {
        mode,
        answered,
        lost,
        qps: answered as f64 / elapsed.as_secs_f64(),
        p50: pct(50),
        p99: pct(99),
        hit_rate: 1.0 - forwarded as f64 / answered.max(1) as f64,
        logged,
        dropped: logger.dropped(),
    })
}

/// Sends this client's share of the queries one at a time and returns the
/// latency of each answered one, plus how many got no answer.
async fn client(server: SocketAddr, index: usize) -> anyhow::Result<(Vec<Duration>, usize)> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    socket.connect(server).await?;
    let mut buf = vec![0; 65535];
    let mut latencies = Vec::new();
    let mut lost = 0;
    for i in 0..QUERIES / CLIENTS {
        let n = (index * 7919 + i * 104_729) % NAMES;
        let id = (i % 65536) as u16;
        let query = query(id, &format!("host{n}.example"))?;
        let start = Instant::now();
        socket.send(&query).await?;
        // Skip stale replies to earlier queries that timed out.
        let answered = timeout(Duration::from_secs(1), async {
            loop {
                let len = socket.recv(&mut buf).await?;
                if buf.get(..2) == Some(&id.to_be_bytes()[..]) && len > 0 {
                    return Ok::<_, std::io::Error>(());
                }
            }
        })
        .await;
        match answered {
            Ok(result) => {
                result?;
                latencies.push(start.elapsed());
            }
            Err(_) => lost += 1,
        }
    }
    Ok((latencies, lost))
}

fn query(id: u16, name: &str) -> anyhow::Result<Vec<u8>> {
    Ok(Message {
        header: Header {
            id,
            rd: true,
            ..Header::default()
        },
        questions: vec![Question {
            name: Name::from_ascii(name)?,
            qtype: rtype::A,
            qclass: class::IN,
        }],
        ..Message::default()
    }
    .to_bytes()?)
}

/// An upstream that answers every A query at once with 192.0.2.1.
async fn fake_upstream() -> anyhow::Result<(SocketAddr, Arc<AtomicUsize>)> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    let addr = socket.local_addr()?;
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    tokio::spawn(async move {
        let mut buf = vec![0; 65535];
        while let Ok((len, from)) = socket.recv_from(&mut buf).await {
            let Ok(query) = Message::parse(&buf[..len]) else {
                continue;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            let reply = reply_to(query);
            if let Some(bytes) = reply {
                let _ = socket.send_to(&bytes, from).await;
            }
        }
    });
    Ok((addr, count))
}

/// An answer with one A record, 192.0.2.1.
fn reply_to(query: Message) -> Option<Vec<u8>> {
    let answers = query
        .questions
        .iter()
        .map(|q| Record {
            name: q.name.clone(),
            class: class::IN,
            ttl: 300,
            data: RData::A(Ipv4Addr::new(192, 0, 2, 1)),
        })
        .collect();
    Message {
        header: Header {
            id: query.header.id,
            qr: true,
            rd: query.header.rd,
            ra: true,
            ..Header::default()
        },
        questions: query.questions,
        answers,
        ..Message::default()
    }
    .to_bytes()
    .ok()
}

/// A DNS-over-TLS upstream with a self-signed certificate for `dns.test`.
/// Returns its address and the certificate to trust.
async fn fake_tls_upstream(
    count: Arc<AtomicUsize>,
) -> anyhow::Result<(SocketAddr, CertificateDer<'static>)> {
    crivo::install_crypto_provider();
    let key = rcgen::generate_simple_self_signed(vec!["dns.test".to_string()])?;
    let cert = key.cert.der().clone();
    let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()));
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], private)?;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (acceptor, count) = (acceptor.clone(), count.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                while let Ok(len) = tls.read_u16().await {
                    let mut buf = vec![0; usize::from(len)];
                    if tls.read_exact(&mut buf).await.is_err() {
                        return;
                    }
                    let Some(reply) = Message::parse(&buf).ok().and_then(reply_to) else {
                        return;
                    };
                    count.fetch_add(1, Ordering::SeqCst);
                    let mut frame = u16::try_from(reply.len())
                        .unwrap_or(0)
                        .to_be_bytes()
                        .to_vec();
                    frame.extend_from_slice(&reply);
                    if tls.write_all(&frame).await.is_err() || tls.flush().await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Ok((addr, cert))
}

/// Waits for the writer thread to catch up, up to 10 seconds.
async fn wait_for_rows(db: &std::path::Path, expected: usize) -> anyhow::Result<i64> {
    let conn = rusqlite::Connection::open(db).context("opening the load-test database")?;
    let expected = i64::try_from(expected)?;
    let mut rows = 0;
    for _ in 0..100 {
        rows = conn.query_row("SELECT count(*) FROM queries", [], |r| r.get(0))?;
        if rows >= expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(rows)
}

fn micros(d: Duration) -> String {
    format!("{}µs", d.as_micros())
}
