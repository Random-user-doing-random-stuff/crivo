//! DNS-over-TLS tests against a local TLS upstream with a self-signed
//! certificate. No internet needed.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crivo::blocklist::LiveBlocklist;
use crivo::config::Config;
use crivo::server::Server;
use crivo::storage::Logger;
use crivo::upstream::{TlsUpstream, Upstream, UpstreamClient};
use crivo_proto::{Header, Message, Name, Question, RData, Record, class, rcode, rtype};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

const NAME: &str = "dns.test";

#[derive(Clone, Copy)]
enum Mode {
    /// Answers every query on a connection, keeping it open.
    Normal,
    /// Closes the connection after each answer.
    CloseAfterEach,
    /// Answers the first query on a connection, then goes silent but keeps
    /// the connection open, like one that died without a reset.
    SilentAfterFirst,
}

struct TlsServer {
    addr: SocketAddr,
    cert: CertificateDer<'static>,
    connections: Arc<AtomicUsize>,
}

/// A self-signed certificate for `name`.
fn certificate(name: &str) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let key = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
    let der = key.cert.der().clone();
    let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()));
    (der, private)
}

/// The answer: one A record, or 60 for `big.test` (too big for 512 bytes).
fn answer(query: &Message) -> Vec<u8> {
    let q = &query.questions[0];
    let count = if q.name == Name::from_ascii("big.test").unwrap() {
        60
    } else {
        1
    };
    Message {
        header: Header {
            id: query.header.id,
            qr: true,
            rd: query.header.rd,
            ra: true,
            ..Header::default()
        },
        questions: query.questions.clone(),
        // Like a real server, answer EDNS queries with an OPT record.
        additionals: query
            .additionals
            .iter()
            .filter(|r| r.data.rtype() == 41)
            .map(|_| Record {
                name: Name::root(),
                class: 1232,
                ttl: 0,
                data: RData::Unknown {
                    rtype: 41,
                    data: vec![],
                },
            })
            .collect(),
        answers: (0..count)
            .map(|i| Record {
                name: q.name.clone(),
                class: class::IN,
                ttl: 60,
                data: RData::A(Ipv4Addr::new(192, 0, 2, i)),
            })
            .collect(),
        ..Message::default()
    }
    .to_bytes()
    .unwrap()
}

async fn tls_server(mode: Mode) -> TlsServer {
    crivo::install_crypto_provider();
    let (cert, key) = certificate(NAME);
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let count = connections.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            let count = count.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let mut answered = 0;
                loop {
                    let Ok(len) = tls.read_u16().await else {
                        return;
                    };
                    let mut buf = vec![0; usize::from(len)];
                    if tls.read_exact(&mut buf).await.is_err() {
                        return;
                    }
                    if let Mode::SilentAfterFirst = mode
                        && answered > 0
                    {
                        continue;
                    }
                    answered += 1;
                    let reply = answer(&Message::parse(&buf).unwrap());
                    tls.write_u16(u16::try_from(reply.len()).unwrap())
                        .await
                        .unwrap();
                    tls.write_all(&reply).await.unwrap();
                    tls.flush().await.unwrap();
                    if let Mode::CloseAfterEach = mode {
                        let _ = tls.shutdown().await;
                        return;
                    }
                }
            });
        }
    });
    TlsServer {
        addr,
        cert,
        connections,
    }
}

async fn crivo(upstream: TlsUpstream) -> SocketAddr {
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: Upstream::Plain("127.0.0.1:9".parse().unwrap()), // unused
        upstream_timeout_ms: 2_000,
        cache_size: 0,
        ..Config::default()
    };
    let client = UpstreamClient::Tls(Arc::new(upstream));
    let server = Server::bind_with_upstream(
        &config,
        LiveBlocklist::default(),
        Logger::disabled(),
        client,
    )
    .await
    .unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.run());
    addr
}

fn query(id: u16, name: &str) -> Vec<u8> {
    Message {
        header: Header {
            id,
            rd: true,
            ..Header::default()
        },
        questions: vec![Question {
            name: Name::from_ascii(name).unwrap(),
            qtype: rtype::A,
            qclass: class::IN,
        }],
        ..Message::default()
    }
    .to_bytes()
    .unwrap()
}

async fn udp(server: SocketAddr, bytes: &[u8]) -> Message {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.send_to(bytes, server).await.unwrap();
    let mut buf = vec![0; 65535];
    let (len, _) = timeout(Duration::from_secs(5), socket.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    Message::parse(&buf[..len]).unwrap()
}

async fn tcp(server: SocketAddr, bytes: &[u8]) -> Message {
    let mut stream = TcpStream::connect(server).await.unwrap();
    stream
        .write_u16(u16::try_from(bytes.len()).unwrap())
        .await
        .unwrap();
    stream.write_all(bytes).await.unwrap();
    let len = stream.read_u16().await.unwrap();
    let mut buf = vec![0; usize::from(len)];
    stream.read_exact(&mut buf).await.unwrap();
    Message::parse(&buf).unwrap()
}

#[tokio::test]
async fn udp_and_tcp_queries_go_over_one_reused_tls_connection() {
    let upstream = tls_server(Mode::Normal).await;
    let server =
        crivo(TlsUpstream::with_root(upstream.addr, NAME, upstream.cert.clone()).unwrap()).await;
    for id in 0..5 {
        let reply = udp(server, &query(id, &format!("host{id}.test"))).await;
        assert_eq!(reply.header.id, id);
        assert_eq!(reply.header.rcode, rcode::NOERROR);
        assert_eq!(reply.answers.len(), 1);
    }
    let reply = tcp(server, &query(9, "tcp.test")).await;
    assert_eq!(reply.answers.len(), 1);
    assert_eq!(
        upstream.connections.load(Ordering::SeqCst),
        1,
        "one handshake, then reuse"
    );
}

#[tokio::test]
async fn wrong_server_name_is_refused() {
    let upstream = tls_server(Mode::Normal).await;
    let server = crivo(
        TlsUpstream::with_root(upstream.addr, "impostor.test", upstream.cert.clone()).unwrap(),
    )
    .await;
    let reply = udp(server, &query(1, "example.test")).await;
    assert_eq!(reply.header.rcode, rcode::SERVFAIL);
    assert_eq!(upstream.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn untrusted_certificate_is_refused() {
    let upstream = tls_server(Mode::Normal).await;
    let (other_root, _) = certificate(NAME);
    let server = crivo(TlsUpstream::with_root(upstream.addr, NAME, other_root).unwrap()).await;
    let reply = udp(server, &query(1, "example.test")).await;
    assert_eq!(reply.header.rcode, rcode::SERVFAIL);
    assert_eq!(upstream.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn answers_too_big_for_udp_are_truncated_and_tcp_gets_them_whole() {
    let upstream = tls_server(Mode::Normal).await;
    let server =
        crivo(TlsUpstream::with_root(upstream.addr, NAME, upstream.cert.clone()).unwrap()).await;
    let reply = udp(server, &query(1, "big.test")).await;
    assert!(
        reply.header.tc,
        "truncated for a client without EDNS (512 bytes)"
    );
    assert!(reply.answers.is_empty());
    assert_eq!(
        reply.questions[0].name,
        Name::from_ascii("big.test").unwrap()
    );

    let reply = tcp(server, &query(2, "big.test")).await;
    assert!(!reply.header.tc);
    assert_eq!(reply.answers.len(), 60);
}

#[tokio::test]
async fn a_connection_closed_by_the_server_is_replaced() {
    let upstream = tls_server(Mode::CloseAfterEach).await;
    let server =
        crivo(TlsUpstream::with_root(upstream.addr, NAME, upstream.cert.clone()).unwrap()).await;
    for id in 0..3 {
        let reply = udp(server, &query(id, &format!("again{id}.test"))).await;
        assert_eq!(reply.header.rcode, rcode::NOERROR, "query {id}");
    }
    assert_eq!(upstream.connections.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_silently_dead_connection_costs_a_short_wait_not_a_failure() {
    let upstream = tls_server(Mode::SilentAfterFirst).await;
    let server =
        crivo(TlsUpstream::with_root(upstream.addr, NAME, upstream.cert.clone()).unwrap()).await;
    assert_eq!(
        udp(server, &query(1, "first.test")).await.header.rcode,
        rcode::NOERROR
    );
    // The pooled connection now never answers. The next query must not wait
    // for the 2 s upstream timeout and fail; it moves to a new connection.
    let started = std::time::Instant::now();
    let reply = udp(server, &query(2, "second.test")).await;
    assert_eq!(reply.header.rcode, rcode::NOERROR);
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(upstream.connections.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn truncated_answers_keep_edns_for_edns_clients() {
    let upstream = tls_server(Mode::Normal).await;
    let server =
        crivo(TlsUpstream::with_root(upstream.addr, NAME, upstream.cert.clone()).unwrap()).await;
    // big.test needs ~1 KB; this client advertises 512 bytes with EDNS.
    let mut q = Message::parse(&query(1, "big.test")).unwrap();
    q.additionals.push(Record {
        name: Name::root(),
        class: 512,
        ttl: 0,
        data: RData::Unknown {
            rtype: 41,
            data: vec![],
        },
    });
    let reply = udp(server, &q.to_bytes().unwrap()).await;
    assert!(reply.header.tc);
    assert!(reply.answers.is_empty());
    let opt = reply.additionals.iter().find(|r| r.data.rtype() == 41);
    assert_eq!(
        opt.map(|r| r.class),
        Some(1232),
        "the upstream's OPT is kept"
    );

    // A client without EDNS gets no OPT back.
    let reply = udp(server, &query(2, "big.test")).await;
    assert!(reply.header.tc && reply.additionals.is_empty());
}
