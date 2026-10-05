//! The DNS server: receives queries over UDP and TCP, answers blocked
//! domains itself, serves cached answers, and forwards everything else to
//! the upstream over the same transport.
//!
//! A UDP client whose answer comes back truncated (TC bit) retries over TCP,
//! and that retry is forwarded over TCP too, so large answers get through
//! without Crivo having to handle truncation itself.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use crivo_proto::{Header, Message, RData, Record, rcode, rtype};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::blocklist::LiveBlocklist;
use crate::cache::Cache;
use crate::config::{BlockResponse, Config};
use crate::storage::{Logger, Outcome, QueryLog, now_ms};
use crate::upstream::UpstreamClient;

/// Largest DNS message: the 16-bit length limit of TCP framing.
const MAX_MESSAGE: usize = 65535;
/// A TCP client that sends nothing, or reads nothing, for this long is
/// disconnected.
const TCP_IDLE: Duration = Duration::from_secs(10);
/// TCP connections served at once. More are closed straight away, so one
/// client can't use up the process's file descriptors and break DNS for
/// everyone.
pub const MAX_TCP_CONNECTIONS: usize = 64;
/// TCP connections one client address may hold at once, so a single device
/// can't take every slot and lock the others out of DNS over TCP (the
/// fallback for answers too big for UDP).
pub const MAX_TCP_PER_CLIENT: usize = 8;
/// Queries being forwarded upstream at once. Each holds a socket (a UDP
/// socket or an upstream TCP connection) until it is answered or times out.
/// Blocked and cached answers need no socket and are never limited.
///
/// Worst case, the caps use 512 forwards + 64 client TCP connections = 576
/// file descriptors, well under the usual default limit of 1,024 that systemd
/// gives a service, leaving room for listeners, SQLite and the dashboard.
pub const MAX_FORWARDS: usize = 512;
/// Forwards one client address may have in progress at once, so one device
/// sending slow queries can't use every forward slot.
pub const MAX_FORWARDS_PER_CLIENT: usize = 64;
/// UDP payload limit for clients that do not advertise one with EDNS.
const CLASSIC_UDP_LIMIT: usize = 512;
/// TTL of blocked answers. Short, so unblocking a domain takes effect soon.
const BLOCKED_TTL: u32 = 60;
/// Type of the EDNS OPT pseudo-record.
const OPT: u16 = 41;

#[derive(Debug, Clone, Copy)]
enum Transport {
    Udp,
    Tcp,
}

pub struct Server {
    udp: UdpSocket,
    tcp: TcpListener,
    resolver: Arc<Resolver>,
}

impl Server {
    /// Binds the UDP socket and TCP listener on the configured address.
    pub async fn bind(
        config: &Config,
        blocklist: LiveBlocklist,
        logger: Logger,
    ) -> anyhow::Result<Self> {
        let upstream = UpstreamClient::from_config(&config.upstream)?;
        Self::bind_with_upstream(config, blocklist, logger, upstream).await
    }

    /// Like [`Server::bind`], with the upstream client given; used by tests
    /// to trust a self-signed DNS-over-TLS server.
    pub async fn bind_with_upstream(
        config: &Config,
        blocklist: LiveBlocklist,
        logger: Logger,
        upstream: UpstreamClient,
    ) -> anyhow::Result<Self> {
        let (udp, tcp) = bind_pair(config.listen).await?;
        Ok(Self {
            udp,
            tcp,
            resolver: Arc::new(Resolver {
                upstream,
                timeout: config.upstream_timeout(),
                blocklist,
                block_response: config.block_response,
                cache: Mutex::new(Cache::new(config.cache_size)),
                logger,
                forwards: Arc::new(Semaphore::new(MAX_FORWARDS)),
                forward_clients: PerClient::new(MAX_FORWARDS_PER_CLIENT),
            }),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.udp.local_addr()
    }

    /// Serves queries until the process exits.
    pub async fn run(self) {
        let udp = serve_udp(Arc::new(self.udp), self.resolver.clone());
        let tcp = serve_tcp(self.tcp, self.resolver);
        tokio::join!(udp, tcp);
    }
}

/// Binds UDP and TCP on the same port. With port 0 (used in tests), the OS
/// picks a free UDP port that may already be taken for TCP, so try again
/// with another one.
async fn bind_pair(listen: SocketAddr) -> anyhow::Result<(UdpSocket, TcpListener)> {
    let mut attempts = 0;
    loop {
        let udp = UdpSocket::bind(listen)
            .await
            .with_context(|| format!("binding UDP {listen}"))?;
        let addr = udp.local_addr()?;
        match TcpListener::bind(addr).await {
            Ok(tcp) => return Ok((udp, tcp)),
            Err(e)
                if listen.port() == 0 && e.kind() == io::ErrorKind::AddrInUse && attempts < 20 =>
            {
                attempts += 1;
            }
            Err(e) => return Err(e).with_context(|| format!("binding TCP {addr}")),
        }
    }
}

async fn serve_udp(socket: Arc<UdpSocket>, resolver: Arc<Resolver>) {
    let mut buf = vec![0; MAX_MESSAGE];
    loop {
        let (len, client) = match socket.recv_from(&mut buf).await {
            Ok(received) => received,
            Err(e) => {
                warn!("UDP receive failed: {e}");
                continue;
            }
        };
        let query = buf[..len].to_vec();
        let (socket, resolver) = (socket.clone(), resolver.clone());
        tokio::spawn(async move {
            if let Some(response) = resolver.handle(&query, client, Transport::Udp).await
                && let Err(e) = socket.send_to(&response, client).await
            {
                debug!(%client, "UDP send failed: {e}");
            }
        });
    }
}

/// Counts what each client holds (TCP connections, or forwards in
/// progress) and refuses more than `max`.
struct PerClient {
    max: usize,
    open: Mutex<HashMap<IpAddr, usize>>,
}

/// One client's claim; gives it back when dropped.
struct ClientSlot {
    clients: Arc<PerClient>,
    ip: IpAddr,
}

/// The address a client is counted under. An IPv6 device can use many
/// addresses within its /64, so those all count as one client.
fn client_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !u128::from(u64::MAX))),
    }
}

impl PerClient {
    fn new(max: usize) -> Arc<Self> {
        Arc::new(Self {
            max,
            open: Mutex::default(),
        })
    }

    fn try_take(self: &Arc<Self>, ip: IpAddr) -> Option<ClientSlot> {
        let ip = client_key(ip);
        let mut open = self.lock();
        let n = open.entry(ip).or_insert(0);
        if *n >= self.max {
            return None;
        }
        *n += 1;
        Some(ClientSlot {
            clients: self.clone(),
            ip,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, usize>> {
        // Each update is one increment or decrement; a poisoned map is intact.
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for ClientSlot {
    fn drop(&mut self) {
        let mut open = self.clients.lock();
        if let Some(n) = open.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.ip);
            }
        }
    }
}

async fn serve_tcp(listener: TcpListener, resolver: Arc<Resolver>) {
    let connections = Arc::new(Semaphore::new(MAX_TCP_CONNECTIONS));
    let clients = PerClient::new(MAX_TCP_PER_CLIENT);
    loop {
        let (stream, client) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                // Usually out of file descriptors; back off instead of spinning.
                warn!("TCP accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        // Dropping `stream` without a slot closes the connection.
        let Some(slot) = clients.try_take(client.ip()) else {
            debug!(%client, "too many TCP connections from this client; closing one");
            continue;
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            debug!(%client, "too many TCP connections; closing one");
            continue;
        };
        let resolver = resolver.clone();
        tokio::spawn(async move {
            let _held = (slot, permit);
            if let Err(e) = serve_tcp_connection(stream, client, &resolver).await {
                debug!(%client, "TCP connection ended: {e}");
            }
        });
    }
}

/// Answers queries on one connection, in order, until the client closes it
/// or goes idle.
async fn serve_tcp_connection(
    mut stream: TcpStream,
    client: SocketAddr,
    resolver: &Resolver,
) -> io::Result<()> {
    loop {
        let query = match timeout(TCP_IDLE, read_frame(&mut stream)).await {
            Ok(Ok(Some(query))) => query,
            Ok(Ok(None)) | Err(_) => return Ok(()),
            Ok(Err(e)) => return Err(e),
        };
        if let Some(response) = resolver.handle(&query, client, Transport::Tcp).await {
            // A client that stops reading would otherwise hold the
            // connection forever.
            match timeout(TCP_IDLE, write_frame(&mut stream, &response)).await {
                Ok(written) => written?,
                Err(_) => return Ok(()),
            }
        }
    }
}

/// Reads one length-prefixed message (RFC 1035 section 4.2.2). `None` means
/// the peer closed the connection between messages.
pub(crate) async fn read_frame(
    stream: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0; 2];
    match stream.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut msg = vec![0; usize::from(u16::from_be_bytes(len))];
    stream.read_exact(&mut msg).await?;
    Ok(Some(msg))
}

pub(crate) async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    msg: &[u8],
) -> io::Result<()> {
    let len = u16::try_from(msg.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let mut frame = Vec::with_capacity(msg.len() + 2);
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(msg);
    stream.write_all(&frame).await
}

struct Resolver {
    upstream: UpstreamClient,
    timeout: Duration,
    blocklist: LiveBlocklist,
    block_response: BlockResponse,
    cache: Mutex<Cache>,
    logger: Logger,
    forwards: Arc<Semaphore>,
    forward_clients: Arc<PerClient>,
}

impl Resolver {
    /// Returns the bytes to send back to the client, or `None` to stay silent.
    async fn handle(
        &self,
        query: &[u8],
        client: SocketAddr,
        transport: Transport,
    ) -> Option<Vec<u8>> {
        let start = Instant::now();
        let msg = match Message::parse(query) {
            Ok(msg) => msg,
            Err(e) => {
                debug!(%client, "malformed query: {e}");
                return format_error(query);
            }
        };
        // Never answer a response: two servers could bounce messages forever.
        if msg.header.qr {
            return None;
        }
        if msg.header.opcode != 0 {
            return reply_to(&msg, rcode::NOTIMP).to_bytes().ok();
        }
        let [question] = msg.questions.as_slice() else {
            return reply_to(&msg, rcode::FORMERR).to_bytes().ok();
        };
        let log = |outcome: Outcome| {
            let elapsed = start.elapsed();
            let event = match outcome {
                Outcome::Forwarded => "forwarded",
                Outcome::Cached => "cache hit",
                Outcome::Blocked => "blocked",
                Outcome::Failed => "upstream failed",
            };
            let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
            debug!(%client, name = %question.name, qtype = question.qtype, ?transport, elapsed_ms, "{event}");
            self.logger.record(QueryLog {
                time: now_ms(),
                client: client.ip(),
                domain: domain_for_log(&question.name),
                qtype: question.qtype,
                outcome,
                latency_us: u32::try_from(elapsed.as_micros()).unwrap_or(u32::MAX),
            });
        };

        if self.blocklist.get().is_blocked(&question.name) {
            log(Outcome::Blocked);
            return self.blocked_reply(&msg).to_bytes().ok();
        }

        let limit = match transport {
            Transport::Udp => udp_limit(&msg),
            Transport::Tcp => MAX_MESSAGE,
        };
        let cached = self.cache().get(&msg, Instant::now());
        // A cached answer too big for this client's UDP limit is fetched
        // again instead, so the upstream can truncate it properly.
        if let Some(bytes) = cached
            .and_then(|m| m.to_bytes().ok())
            .filter(|b| b.len() <= limit)
        {
            log(Outcome::Cached);
            return Some(bytes);
        }

        // Over the limits, answer SERVFAIL at once: the client retries later
        // instead of waiting, and no socket is used.
        let slots = self
            .forward_clients
            .try_take(client.ip())
            .zip(self.forwards.clone().try_acquire_owned().ok());
        let Some(_slots) = slots else {
            debug!(%client, name = %question.name, "too many forwards in progress");
            log(Outcome::Failed);
            return reply_to(&msg, rcode::SERVFAIL).to_bytes().ok();
        };

        let forward = async {
            match (&self.upstream, transport) {
                (UpstreamClient::Plain(addr), Transport::Udp) => {
                    self.forward_udp(*addr, query, &msg).await
                }
                (UpstreamClient::Plain(addr), Transport::Tcp) => {
                    self.forward_tcp(*addr, query, &msg).await
                }
                // DNS-over-TLS carries both UDP and TCP clients' queries.
                (UpstreamClient::Tls(tls), _) => {
                    let bytes = tls
                        .exchange(query, |b| parse_reply(b, &msg).is_some())
                        .await?;
                    let response = parse_reply(&bytes, &msg).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "reply does not match the query")
                    })?;
                    Ok((bytes, response))
                }
            }
        };
        let result = match timeout(self.timeout, forward).await {
            Ok(result) => result,
            Err(_) => Err(io::Error::from(io::ErrorKind::TimedOut)),
        };
        match result {
            Ok((bytes, response)) => {
                let rcode = response.header.rcode;
                let opt = response
                    .additionals
                    .iter()
                    .find(|r| r.data.rtype() == OPT)
                    .cloned();
                // Answers to CD ("checking disabled") queries skipped DNSSEC
                // validation, so they must not be served to other clients.
                if msg.header.z & 1 == 0 {
                    self.cache().insert(response, Instant::now());
                }
                log(Outcome::Forwarded);
                // An answer that came over TLS can be bigger than this UDP
                // client accepts; tell it to retry over TCP, as a plain
                // upstream would have.
                if let Transport::Udp = transport
                    && bytes.len() > udp_limit(&msg)
                {
                    let mut truncated = reply_to(&msg, rcode);
                    truncated.header.tc = true;
                    // EDNS clients must get the OPT record back (RFC 6891).
                    if msg.additionals.iter().any(|r| r.data.rtype() == OPT) {
                        truncated.additionals.extend(opt);
                    }
                    return truncated.to_bytes().ok();
                }
                Some(bytes)
            }
            Err(e) => {
                warn!(name = %question.name, ?transport, "upstream failed: {e}");
                log(Outcome::Failed);
                reply_to(&msg, rcode::SERVFAIL).to_bytes().ok()
            }
        }
    }

    /// The cache lock is never held across an `.await`, and a panic while
    /// holding it cannot leave the map half-updated, so a poisoned lock is
    /// safe to keep using.
    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn blocked_reply(&self, query: &Message) -> Message {
        let mut reply = reply_to(query, rcode::NOERROR);
        match self.block_response {
            BlockResponse::Nxdomain => reply.header.rcode = rcode::NXDOMAIN,
            BlockResponse::NullIp => {
                for q in &query.questions {
                    let data = match q.qtype {
                        rtype::A => RData::A(Ipv4Addr::UNSPECIFIED),
                        rtype::AAAA => RData::Aaaa(Ipv6Addr::UNSPECIFIED),
                        // Other types get an empty answer ("no such record").
                        _ => continue,
                    };
                    reply.answers.push(Record {
                        name: q.name.clone(),
                        class: q.qclass,
                        ttl: BLOCKED_TTL,
                        data,
                    });
                }
            }
        }
        reply
    }

    /// Sends the query from a fresh socket, so each query gets a new random
    /// source port (one of the defences against cache poisoning), and waits
    /// for a reply that matches it.
    async fn forward_udp(
        &self,
        upstream: SocketAddr,
        query: &[u8],
        msg: &Message,
    ) -> io::Result<(Vec<u8>, Message)> {
        let local = if upstream.is_ipv4() {
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
        } else {
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
        };
        let socket = UdpSocket::bind(local).await?;
        // A connected socket only receives datagrams from the upstream address.
        socket.connect(upstream).await?;
        socket.send(query).await?;
        let mut buf = vec![0; MAX_MESSAGE];
        loop {
            let len = socket.recv(&mut buf).await?;
            let bytes = &buf[..len];
            if let Some(response) = parse_reply(bytes, msg) {
                return Ok((bytes.to_vec(), response));
            }
            // Possibly spoofed. Keep waiting for the real one until the timeout.
            debug!("ignoring an upstream reply that does not match the query");
        }
    }

    async fn forward_tcp(
        &self,
        upstream: SocketAddr,
        query: &[u8],
        msg: &Message,
    ) -> io::Result<(Vec<u8>, Message)> {
        let mut stream = TcpStream::connect(upstream).await?;
        write_frame(&mut stream, query).await?;
        let bytes = read_frame(&mut stream)
            .await?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let response = parse_reply(&bytes, msg).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "reply does not match the query")
        })?;
        Ok((bytes, response))
    }
}

/// Lowercase without the trailing dot, as people write domains.
fn domain_for_log(name: &crivo_proto::Name) -> String {
    let text = name.to_string().to_ascii_lowercase();
    match text.strip_suffix('.') {
        Some(stripped) if !stripped.is_empty() => stripped.to_string(),
        _ => text,
    }
}

/// The reply, if it is a valid response with the query's ID and question.
fn parse_reply(bytes: &[u8], query: &Message) -> Option<Message> {
    Message::parse(bytes)
        .ok()
        .filter(|r| r.header.qr && r.header.id == query.header.id && r.questions == query.questions)
}

/// The largest UDP response the client accepts: its EDNS payload size, or
/// 512 bytes without EDNS (RFC 6891 section 6.2.3).
fn udp_limit(query: &Message) -> usize {
    query
        .additionals
        .iter()
        .find(|r| r.data.rtype() == OPT)
        .map_or(CLASSIC_UDP_LIMIT, |opt| {
            usize::from(opt.class).max(CLASSIC_UDP_LIMIT)
        })
}

/// An empty response to `query` with the given rcode, echoing the question.
fn reply_to(query: &Message, rcode: u8) -> Message {
    Message {
        header: Header {
            id: query.header.id,
            qr: true,
            opcode: query.header.opcode,
            rd: query.header.rd,
            ra: true,
            rcode,
            ..Header::default()
        },
        questions: query.questions.clone(),
        ..Message::default()
    }
}

/// FORMERR for bytes that did not parse. Only answered when there is a whole
/// header that is not itself a response, so random junk gets silence.
fn format_error(query: &[u8]) -> Option<Vec<u8>> {
    let header = query.get(..12)?;
    let is_response = header[2] & 0x80 != 0;
    if is_response {
        return None;
    }
    let reply = Message {
        header: Header {
            id: u16::from_be_bytes([header[0], header[1]]),
            qr: true,
            ra: true,
            rcode: rcode::FORMERR,
            ..Header::default()
        },
        ..Message::default()
    };
    reply.to_bytes().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crivo_proto::Name;

    fn query_with_opt(payload: Option<u16>) -> Message {
        let mut q = Message::default();
        if let Some(payload) = payload {
            q.additionals.push(Record {
                name: Name::root(),
                class: payload,
                ttl: 0,
                data: RData::Unknown {
                    rtype: OPT,
                    data: vec![],
                },
            });
        }
        q
    }

    #[test]
    fn ipv6_clients_are_counted_per_64() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:bbbb::9".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(client_key(a), client_key(b));
        assert_ne!(client_key(a), client_key(other));
        let v4: IpAddr = "192.168.1.5".parse().unwrap();
        assert_eq!(client_key(v4), v4);

        let clients = PerClient::new(2);
        let first = clients.try_take(a).unwrap();
        let _second = clients.try_take(b).unwrap();
        assert!(clients.try_take(a).is_none(), "same /64 shares the limit");
        assert!(clients.try_take(other).is_some());
        drop(first);
        assert!(
            clients.try_take(b).is_some(),
            "released slots can be reused"
        );
    }

    #[test]
    fn log_domains_are_lowercase_without_trailing_dot() {
        assert_eq!(
            domain_for_log(&Name::from_ascii("WWW.Example.COM").unwrap()),
            "www.example.com"
        );
        assert_eq!(domain_for_log(&Name::root()), ".");
    }

    #[test]
    fn udp_limit_follows_edns_with_a_512_byte_floor() {
        assert_eq!(udp_limit(&query_with_opt(None)), 512);
        assert_eq!(udp_limit(&query_with_opt(Some(1232))), 1232);
        assert_eq!(udp_limit(&query_with_opt(Some(100))), 512);
    }
}
