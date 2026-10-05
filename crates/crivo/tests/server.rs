//! Server tests (forwarding, blocking, caching) against a fake upstream on
//! localhost. No internet needed.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crivo::blocklist::{Blocklist, LiveBlocklist};
use crivo::config::{BlockResponse, Config};
use crivo::server::{MAX_FORWARDS_PER_CLIENT, MAX_TCP_CONNECTIONS, MAX_TCP_PER_CLIENT, Server};
use crivo::storage::Logger;
use crivo_proto::{Header, Message, Name, Question, RData, Record, class, rcode, rtype};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;

/// Answer the fake upstream gives over UDP.
const UDP_ANSWER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
/// Answer the fake upstream gives over TCP, to tell the two paths apart.
const TCP_ANSWER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
/// What a spoofed reply (wrong ID) claims.
const SPOOFED_ANSWER: Ipv4Addr = Ipv4Addr::new(6, 6, 6, 6);

#[derive(Clone, Copy)]
enum Upstream {
    /// Answers every query.
    Answers,
    /// Never answers.
    Silent,
    /// Sends a reply with the wrong ID first, then the real one.
    SpoofsFirst,
}

fn answer(query: &Message, ip: Ipv4Addr, id: u16) -> Vec<u8> {
    let question = &query.questions[0];
    Message {
        header: Header {
            id,
            qr: true,
            rd: query.header.rd,
            ra: true,
            ..Header::default()
        },
        questions: query.questions.clone(),
        answers: vec![Record {
            name: question.name.clone(),
            class: class::IN,
            ttl: 60,
            data: RData::A(ip),
        }],
        ..Message::default()
    }
    .to_bytes()
    .unwrap()
}

/// Starts a fake upstream on one port for both UDP and TCP. Returns its
/// address and a count of the queries it has received.
async fn fake_upstream(behaviour: Upstream) -> (SocketAddr, Arc<AtomicUsize>) {
    // The free UDP port the OS picks may be taken for TCP; try another.
    let (udp, tcp, addr) = loop {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp.local_addr().unwrap();
        if let Ok(tcp) = TcpListener::bind(addr).await {
            break (udp, tcp, addr);
        }
    };
    let queries = Arc::new(AtomicUsize::new(0));
    let (udp_count, tcp_count) = (queries.clone(), queries.clone());

    tokio::spawn(async move {
        let mut buf = vec![0; 65535];
        loop {
            let (len, from) = udp.recv_from(&mut buf).await.unwrap();
            let query = Message::parse(&buf[..len]).unwrap();
            udp_count.fetch_add(1, Ordering::SeqCst);
            let id = query.header.id;
            match behaviour {
                Upstream::Silent => {}
                Upstream::Answers => {
                    udp.send_to(&answer(&query, UDP_ANSWER, id), from)
                        .await
                        .unwrap();
                }
                Upstream::SpoofsFirst => {
                    let spoofed = answer(&query, SPOOFED_ANSWER, id.wrapping_add(1));
                    udp.send_to(&spoofed, from).await.unwrap();
                    udp.send_to(&answer(&query, UDP_ANSWER, id), from)
                        .await
                        .unwrap();
                }
            }
        }
    });

    tokio::spawn(async move {
        loop {
            let (mut stream, _) = tcp.accept().await.unwrap();
            let count = tcp_count.clone();
            tokio::spawn(async move {
                let query = read_frame(&mut stream).await;
                let query = Message::parse(&query).unwrap();
                count.fetch_add(1, Ordering::SeqCst);
                if let Upstream::Answers = behaviour {
                    write_frame(&mut stream, &answer(&query, TCP_ANSWER, query.header.id)).await;
                }
                // Hold the connection open so a silent upstream stays silent.
                let _ = stream.read_u8().await;
            });
        }
    });

    (addr, queries)
}

fn test_config(upstream: SocketAddr) -> Config {
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        upstream: crivo::upstream::Upstream::Plain(upstream),
        upstream_timeout_ms: 300,
        ..Config::default()
    }
}

/// Starts Crivo on a free localhost port, forwarding to `upstream`.
async fn crivo(upstream: SocketAddr) -> SocketAddr {
    start(test_config(upstream), Blocklist::default()).await
}

async fn start(config: Config, blocklist: Blocklist) -> SocketAddr {
    let server = Server::bind(&config, LiveBlocklist::new(blocklist), Logger::disabled())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.run());
    addr
}

fn query(id: u16, name: &str) -> Message {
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
}

/// Sends raw bytes over UDP and returns the reply, or `None` after 1 second.
async fn udp_exchange(server: SocketAddr, bytes: &[u8]) -> Option<Message> {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.send_to(bytes, server).await.unwrap();
    let mut buf = vec![0; 65535];
    let (len, _) = timeout(Duration::from_secs(1), socket.recv_from(&mut buf))
        .await
        .ok()?
        .unwrap();
    Some(Message::parse(&buf[..len]).unwrap())
}

async fn read_frame(stream: &mut TcpStream) -> Vec<u8> {
    let len = stream.read_u16().await.unwrap();
    let mut buf = vec![0; usize::from(len)];
    stream.read_exact(&mut buf).await.unwrap();
    buf
}

async fn write_frame(stream: &mut TcpStream, msg: &[u8]) {
    stream
        .write_u16(u16::try_from(msg.len()).unwrap())
        .await
        .unwrap();
    stream.write_all(msg).await.unwrap();
}

fn only_a(reply: &Message) -> Ipv4Addr {
    match reply.answers.as_slice() {
        [
            Record {
                data: RData::A(ip), ..
            },
        ] => *ip,
        other => panic!("expected one A record, got {other:?}"),
    }
}

#[tokio::test]
async fn udp_query_is_forwarded() {
    let server = crivo(fake_upstream(Upstream::Answers).await.0).await;
    let q = query(0x1234, "example.com");
    let reply = udp_exchange(server, &q.to_bytes().unwrap()).await.unwrap();
    assert_eq!(reply.header.id, 0x1234);
    assert_eq!(reply.header.rcode, rcode::NOERROR);
    assert_eq!(reply.questions, q.questions);
    assert_eq!(only_a(&reply), UDP_ANSWER);
}

#[tokio::test]
async fn tcp_queries_are_forwarded_over_tcp_on_one_connection() {
    let server = crivo(fake_upstream(Upstream::Answers).await.0).await;
    let mut stream = TcpStream::connect(server).await.unwrap();
    for (id, name) in [(1, "example.com"), (2, "example.org")] {
        write_frame(&mut stream, &query(id, name).to_bytes().unwrap()).await;
        let reply = Message::parse(&read_frame(&mut stream).await).unwrap();
        assert_eq!(reply.header.id, id);
        assert_eq!(reply.questions[0].name, Name::from_ascii(name).unwrap());
        assert_eq!(only_a(&reply), TCP_ANSWER);
    }
}

#[tokio::test]
async fn silent_upstream_gives_servfail() {
    let server = crivo(fake_upstream(Upstream::Silent).await.0).await;
    let q = query(7, "example.com");
    let reply = udp_exchange(server, &q.to_bytes().unwrap()).await.unwrap();
    assert_eq!(reply.header.id, 7);
    assert!(reply.header.qr);
    assert_eq!(reply.header.rcode, rcode::SERVFAIL);
    assert_eq!(reply.questions, q.questions);

    let mut stream = TcpStream::connect(server).await.unwrap();
    write_frame(&mut stream, &q.to_bytes().unwrap()).await;
    let reply = Message::parse(&read_frame(&mut stream).await).unwrap();
    assert_eq!(reply.header.rcode, rcode::SERVFAIL);
}

#[tokio::test]
async fn unreachable_upstream_gives_servfail() {
    // A port that was just free: nothing is listening there.
    let closed = UdpSocket::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let server = crivo(closed).await;
    let reply = udp_exchange(server, &query(9, "example.com").to_bytes().unwrap())
        .await
        .unwrap();
    assert_eq!(reply.header.rcode, rcode::SERVFAIL);
}

#[tokio::test]
async fn spoofed_reply_with_wrong_id_is_ignored() {
    let server = crivo(fake_upstream(Upstream::SpoofsFirst).await.0).await;
    let reply = udp_exchange(server, &query(42, "example.com").to_bytes().unwrap())
        .await
        .unwrap();
    assert_eq!(reply.header.id, 42);
    assert_eq!(only_a(&reply), UDP_ANSWER);
}

#[tokio::test]
async fn malformed_query_gets_formerr() {
    let server = crivo(fake_upstream(Upstream::Answers).await.0).await;
    // A header that promises one question, with no question after it.
    let bytes = [0xAB, 0xCD, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    let reply = udp_exchange(server, &bytes).await.unwrap();
    assert_eq!(reply.header.id, 0xABCD);
    assert_eq!(reply.header.rcode, rcode::FORMERR);
}

#[tokio::test]
async fn query_without_exactly_one_question_gets_formerr() {
    let server = crivo(fake_upstream(Upstream::Answers).await.0).await;
    let mut q = query(5, "example.com");
    q.questions.push(q.questions[0].clone());
    let reply = udp_exchange(server, &q.to_bytes().unwrap()).await.unwrap();
    assert_eq!(reply.header.rcode, rcode::FORMERR);

    q.questions.clear();
    let reply = udp_exchange(server, &q.to_bytes().unwrap()).await.unwrap();
    assert_eq!(reply.header.rcode, rcode::FORMERR);
}

#[tokio::test]
async fn non_standard_opcode_gets_notimp() {
    let server = crivo(fake_upstream(Upstream::Answers).await.0).await;
    let mut q = query(6, "example.com");
    q.header.opcode = 2; // STATUS
    let reply = udp_exchange(server, &q.to_bytes().unwrap()).await.unwrap();
    assert_eq!(reply.header.rcode, rcode::NOTIMP);
}

#[tokio::test]
async fn junk_and_responses_get_no_reply() {
    let server = crivo(fake_upstream(Upstream::Answers).await.0).await;
    assert!(udp_exchange(server, b"hi").await.is_none());

    let mut response = query(8, "example.com");
    response.header.qr = true;
    assert!(
        udp_exchange(server, &response.to_bytes().unwrap())
            .await
            .is_none()
    );

    // The server still works afterwards.
    assert!(
        udp_exchange(server, &query(9, "example.com").to_bytes().unwrap())
            .await
            .is_some()
    );
}

fn query_type(id: u16, name: &str, qtype: u16) -> Message {
    let mut q = query(id, name);
    q.questions[0].qtype = qtype;
    q
}

fn tracker_blocklist() -> Blocklist {
    let mut list = Blocklist::default();
    list.add_hosts("0.0.0.0 tracker.example");
    list.allow("cdn.tracker.example");
    list
}

#[tokio::test]
async fn blocked_domains_get_null_ips_without_reaching_the_upstream() {
    let (upstream, queries) = fake_upstream(Upstream::Answers).await;
    let server = start(test_config(upstream), tracker_blocklist()).await;

    let reply = udp_exchange(server, &query(1, "ads.Tracker.example").to_bytes().unwrap())
        .await
        .unwrap();
    assert_eq!(reply.header.id, 1);
    assert_eq!(reply.header.rcode, rcode::NOERROR);
    assert_eq!(only_a(&reply), Ipv4Addr::UNSPECIFIED);

    let reply = udp_exchange(
        server,
        &query_type(2, "tracker.example", rtype::AAAA)
            .to_bytes()
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(
        matches!(reply.answers.as_slice(), [Record { data: RData::Aaaa(ip), .. }] if *ip == Ipv6Addr::UNSPECIFIED)
    );

    // Other types get NOERROR with no records.
    let reply = udp_exchange(
        server,
        &query_type(3, "tracker.example", rtype::MX)
            .to_bytes()
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(reply.header.rcode, rcode::NOERROR);
    assert!(reply.answers.is_empty());

    assert_eq!(queries.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn nxdomain_block_response() {
    let (upstream, _) = fake_upstream(Upstream::Answers).await;
    let config = Config {
        block_response: BlockResponse::Nxdomain,
        ..test_config(upstream)
    };
    let server = start(config, tracker_blocklist()).await;
    let reply = udp_exchange(server, &query(1, "tracker.example").to_bytes().unwrap())
        .await
        .unwrap();
    assert_eq!(reply.header.rcode, rcode::NXDOMAIN);
    assert!(reply.answers.is_empty());
}

#[tokio::test]
async fn allowlisted_and_unlisted_domains_are_forwarded() {
    let (upstream, queries) = fake_upstream(Upstream::Answers).await;
    let server = start(test_config(upstream), tracker_blocklist()).await;
    for name in ["img.cdn.tracker.example", "example.com"] {
        let reply = udp_exchange(server, &query(1, name).to_bytes().unwrap())
            .await
            .unwrap();
        assert_eq!(only_a(&reply), UDP_ANSWER, "{name}");
    }
    assert_eq!(queries.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn repeated_query_is_answered_from_the_cache() {
    let (upstream, queries) = fake_upstream(Upstream::Answers).await;
    let server = crivo(upstream).await;

    let first = udp_exchange(server, &query(1, "example.com").to_bytes().unwrap())
        .await
        .unwrap();
    let q = query(2, "EXAMPLE.com");
    let second = udp_exchange(server, &q.to_bytes().unwrap()).await.unwrap();

    assert_eq!(
        queries.load(Ordering::SeqCst),
        1,
        "second query must not reach the upstream"
    );
    assert_eq!(second.header.id, 2);
    assert_eq!(second.questions, q.questions, "client's own case is echoed");
    assert_eq!(only_a(&second), only_a(&first));
    assert!(second.answers[0].ttl <= first.answers[0].ttl);

    // The cache is shared between UDP and TCP.
    let mut stream = TcpStream::connect(server).await.unwrap();
    write_frame(&mut stream, &query(3, "example.com").to_bytes().unwrap()).await;
    let reply = Message::parse(&read_frame(&mut stream).await).unwrap();
    assert_eq!(only_a(&reply), UDP_ANSWER);
    assert_eq!(queries.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cache_size_zero_always_forwards() {
    let (upstream, queries) = fake_upstream(Upstream::Answers).await;
    let config = Config {
        cache_size: 0,
        ..test_config(upstream)
    };
    let server = start(config, Blocklist::default()).await;
    for id in 0..3 {
        udp_exchange(server, &query(id, "example.com").to_bytes().unwrap())
            .await
            .unwrap();
    }
    assert_eq!(queries.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn failures_are_not_cached() {
    let (upstream, queries) = fake_upstream(Upstream::Silent).await;
    let server = crivo(upstream).await;
    for id in 0..2 {
        let reply = udp_exchange(server, &query(id, "example.com").to_bytes().unwrap())
            .await
            .unwrap();
        assert_eq!(reply.header.rcode, rcode::SERVFAIL);
    }
    assert_eq!(queries.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn answered_queries_are_logged_to_sqlite_with_their_outcome() {
    let dir = std::env::temp_dir().join(format!("crivo-server-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("crivo.db");

    let (upstream, _) = fake_upstream(Upstream::Answers).await;
    let logger = Logger::start(&db, 7).unwrap();
    let server = Server::bind(
        &test_config(upstream),
        LiveBlocklist::new(tracker_blocklist()),
        logger,
    )
    .await
    .unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.run());

    for (id, name) in [
        (1, "Example.COM"),
        (2, "example.com"),
        (3, "ads.tracker.example"),
    ] {
        udp_exchange(addr, &query(id, name).to_bytes().unwrap())
            .await
            .unwrap();
    }
    // Junk is not logged: it has no domain.
    assert!(udp_exchange(addr, b"junk").await.is_none());

    let conn = rusqlite::Connection::open(&db).unwrap();
    let mut rows: Vec<(String, i64, i64)> = Vec::new();
    for _ in 0..50 {
        let mut stmt = conn
            .prepare("SELECT domain, qtype, outcome FROM queries ORDER BY id")
            .unwrap();
        rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        if rows.len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let expected = [
        ("example.com".to_string(), 1, 0),         // forwarded
        ("example.com".to_string(), 1, 1),         // cached
        ("ads.tracker.example".to_string(), 1, 2), // blocked
    ];
    assert_eq!(rows, expected);
    let client: String = conn
        .query_row("SELECT client FROM queries LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(client, "127.0.0.1");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Connects from a given loopback address, to act as a separate device.
async fn connect_from(ip: [u8; 4], server: SocketAddr) -> TcpStream {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(SocketAddr::from((ip, 0))).unwrap();
    socket.connect(server).await.unwrap()
}

/// Opens a connection and proves it is served by answering a query on it.
async fn served(ip: [u8; 4], server: SocketAddr, id: u16) -> TcpStream {
    let mut stream = connect_from(ip, server).await;
    write_frame(&mut stream, &query(id, "example.com").to_bytes().unwrap()).await;
    assert_eq!(
        Message::parse(&read_frame(&mut stream).await)
            .unwrap()
            .header
            .id,
        id
    );
    stream
}

async fn is_closed(mut stream: TcpStream) -> bool {
    let _ = stream.write_all(&[0, 12]).await;
    let mut byte = [0u8; 1];
    matches!(
        timeout(Duration::from_secs(2), stream.read(&mut byte)).await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

#[tokio::test]
async fn one_client_cannot_take_every_tcp_slot() {
    let (upstream, _) = fake_upstream(Upstream::Answers).await;
    let server = crivo(upstream).await;
    let mut held = Vec::new();
    for id in 0..MAX_TCP_PER_CLIENT {
        held.push(served([127, 0, 0, 2], server, u16::try_from(id).unwrap()).await);
    }
    assert!(is_closed(connect_from([127, 0, 0, 2], server).await).await);
    // Another device is still served.
    served([127, 0, 0, 3], server, 99).await;
    // Closing one of the first client's connections gives it a slot back.
    drop(held.pop());
    tokio::time::sleep(Duration::from_millis(100)).await;
    served([127, 0, 0, 2], server, 100).await;
}

#[tokio::test]
async fn tcp_connections_beyond_the_global_cap_are_closed() {
    let (upstream, _) = fake_upstream(Upstream::Answers).await;
    let server = crivo(upstream).await;
    // Fill every slot from enough devices to stay under the per-client cap.
    let mut held = Vec::new();
    for i in 0..MAX_TCP_CONNECTIONS {
        let device = u8::try_from(10 + i / MAX_TCP_PER_CLIENT).unwrap();
        held.push(served([127, 0, 0, device], server, u16::try_from(i).unwrap()).await);
    }
    assert!(is_closed(connect_from([127, 0, 0, 200], server).await).await);
    drop(held.pop());
    tokio::time::sleep(Duration::from_millis(100)).await;
    served([127, 0, 0, 200], server, 7).await;
}

#[tokio::test]
async fn answers_to_cd_queries_are_not_cached() {
    let (upstream, queries) = fake_upstream(Upstream::Answers).await;
    let server = crivo(upstream).await;
    // The fake upstream does not echo the CD bit, so this tests that the
    // decision is made on the client's query, not on the upstream's reply.
    let mut cd = query(1, "example.com");
    cd.header.z = 0b001;
    udp_exchange(server, &cd.to_bytes().unwrap()).await.unwrap();
    udp_exchange(server, &query(2, "example.com").to_bytes().unwrap())
        .await
        .unwrap();
    assert_eq!(
        queries.load(Ordering::SeqCst),
        2,
        "the CD answer must not be cached"
    );
}

#[tokio::test]
async fn a_slow_client_cannot_use_every_forward_or_stop_cached_and_blocked_answers() {
    let (upstream, _) = fake_upstream(Upstream::Silent).await;
    let config = Config {
        upstream_timeout_ms: 3_000,
        ..test_config(upstream)
    };
    let server = start(config, tracker_blocklist()).await;

    // One client starts as many forwards as it may; the silent upstream
    // keeps them all waiting.
    let socket = UdpSocket::bind("127.0.0.2:0").await.unwrap();
    for i in 0..MAX_FORWARDS_PER_CLIENT {
        let q = query(u16::try_from(i).unwrap(), &format!("slow{i}.example"));
        socket
            .send_to(&q.to_bytes().unwrap(), server)
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Its next forward is refused at once instead of waiting 3 s.
    let started = std::time::Instant::now();
    let q = query(999, "one-more.example").to_bytes().unwrap();
    socket.send_to(&q, server).await.unwrap();
    let mut buf = vec![0; 512];
    let reply = loop {
        let (len, _) = timeout(Duration::from_secs(1), socket.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let reply = Message::parse(&buf[..len]).unwrap();
        if reply.header.id == 999 {
            break reply;
        }
    };
    assert_eq!(reply.header.rcode, rcode::SERVFAIL);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "refused immediately"
    );

    // Blocked answers still work for that client, and other clients can
    // still forward (their query reaches the upstream and times out, rather
    // than being refused at once).
    let other = UdpSocket::bind("127.0.0.3:0").await.unwrap();
    other.connect(server).await.unwrap();
    other
        .send(&query(1, "ads.tracker.example").to_bytes().unwrap())
        .await
        .unwrap();
    let len = timeout(Duration::from_secs(1), other.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        only_a(&Message::parse(&buf[..len]).unwrap()),
        Ipv4Addr::UNSPECIFIED
    );
    socket
        .send_to(
            &query(1000, "ads.tracker.example").to_bytes().unwrap(),
            server,
        )
        .await
        .unwrap();
    let blocked = loop {
        let (len, _) = timeout(Duration::from_secs(1), socket.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let reply = Message::parse(&buf[..len]).unwrap();
        if reply.header.id == 1000 {
            break reply;
        }
    };
    assert_eq!(only_a(&blocked), Ipv4Addr::UNSPECIFIED);
    let started = std::time::Instant::now();
    other
        .send(&query(2, "other-client.example").to_bytes().unwrap())
        .await
        .unwrap();
    let len = timeout(Duration::from_secs(5), other.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        Message::parse(&buf[..len]).unwrap().header.rcode,
        rcode::SERVFAIL
    );
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "other client's forward was attempted, not refused"
    );
}
