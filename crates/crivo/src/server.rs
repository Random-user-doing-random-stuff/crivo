//! The DNS server: receives queries over UDP and TCP and forwards them to the
//! upstream over the same transport.
//!
//! A UDP client whose answer comes back truncated (TC bit) retries over TCP,
//! and that retry is forwarded over TCP too, so large answers get through
//! without Crivo having to handle truncation itself.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use crivo_proto::{Header, Message, rcode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::config::Config;

/// Largest DNS message: the 16-bit length limit of TCP framing.
const MAX_MESSAGE: usize = 65535;
/// A TCP client that sends nothing for this long is disconnected.
const TCP_IDLE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
enum Transport {
    Udp,
    Tcp,
}

pub struct Server {
    udp: UdpSocket,
    tcp: TcpListener,
    forwarder: Arc<Forwarder>,
}

impl Server {
    /// Binds the UDP socket and TCP listener on the configured address.
    pub async fn bind(config: &Config) -> anyhow::Result<Self> {
        let udp = UdpSocket::bind(config.listen)
            .await
            .with_context(|| format!("binding UDP {}", config.listen))?;
        // Bind TCP to the port UDP actually got, so port 0 (used in tests)
        // gives the same port for both.
        let addr = udp.local_addr()?;
        let tcp = TcpListener::bind(addr)
            .await
            .with_context(|| format!("binding TCP {addr}"))?;
        Ok(Self {
            udp,
            tcp,
            forwarder: Arc::new(Forwarder {
                upstream: config.upstream,
                timeout: config.upstream_timeout(),
            }),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.udp.local_addr()
    }

    /// Serves queries until the process exits.
    pub async fn run(self) {
        let udp = serve_udp(Arc::new(self.udp), self.forwarder.clone());
        let tcp = serve_tcp(self.tcp, self.forwarder);
        tokio::join!(udp, tcp);
    }
}

async fn serve_udp(socket: Arc<UdpSocket>, forwarder: Arc<Forwarder>) {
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
        let (socket, forwarder) = (socket.clone(), forwarder.clone());
        // ponytail: one task per query with no cap; add a semaphore if a
        // flood on the LAN ever becomes a real concern.
        tokio::spawn(async move {
            if let Some(response) = forwarder.handle(&query, client, Transport::Udp).await
                && let Err(e) = socket.send_to(&response, client).await
            {
                debug!(%client, "UDP send failed: {e}");
            }
        });
    }
}

async fn serve_tcp(listener: TcpListener, forwarder: Arc<Forwarder>) {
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
        let forwarder = forwarder.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_tcp_connection(stream, client, &forwarder).await {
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
    forwarder: &Forwarder,
) -> io::Result<()> {
    loop {
        let query = match timeout(TCP_IDLE, read_frame(&mut stream)).await {
            Ok(Ok(Some(query))) => query,
            Ok(Ok(None)) | Err(_) => return Ok(()),
            Ok(Err(e)) => return Err(e),
        };
        if let Some(response) = forwarder.handle(&query, client, Transport::Tcp).await {
            write_frame(&mut stream, &response).await?;
        }
    }
}

/// Reads one length-prefixed message (RFC 1035 section 4.2.2). `None` means
/// the peer closed the connection between messages.
async fn read_frame(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Vec<u8>>> {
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

async fn write_frame(stream: &mut (impl AsyncWrite + Unpin), msg: &[u8]) -> io::Result<()> {
    let len = u16::try_from(msg.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let mut frame = Vec::with_capacity(msg.len() + 2);
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(msg);
    stream.write_all(&frame).await
}

struct Forwarder {
    upstream: SocketAddr,
    timeout: Duration,
}

impl Forwarder {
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
            return error_reply(&msg, rcode::NOTIMP);
        }
        let [question] = msg.questions.as_slice() else {
            return error_reply(&msg, rcode::FORMERR);
        };

        let forward = async {
            match transport {
                Transport::Udp => self.forward_udp(query, &msg).await,
                Transport::Tcp => self.forward_tcp(query, &msg).await,
            }
        };
        let result = match timeout(self.timeout, forward).await {
            Ok(result) => result,
            Err(_) => Err(io::Error::from(io::ErrorKind::TimedOut)),
        };
        match result {
            Ok(response) => {
                debug!(
                    %client,
                    name = %question.name,
                    qtype = question.qtype,
                    ?transport,
                    elapsed_ms = start.elapsed().as_secs_f64() * 1000.0,
                    "forwarded"
                );
                Some(response)
            }
            Err(e) => {
                warn!(name = %question.name, ?transport, "upstream failed: {e}");
                error_reply(&msg, rcode::SERVFAIL)
            }
        }
    }

    /// Sends the query from a fresh socket, so each query gets a new random
    /// source port (one of the defences against cache poisoning), and waits
    /// for a reply that matches it.
    async fn forward_udp(&self, query: &[u8], msg: &Message) -> io::Result<Vec<u8>> {
        let local = if self.upstream.is_ipv4() {
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
        } else {
            SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
        };
        let socket = UdpSocket::bind(local).await?;
        // A connected socket only receives datagrams from the upstream address.
        socket.connect(self.upstream).await?;
        socket.send(query).await?;
        let mut buf = vec![0; MAX_MESSAGE];
        loop {
            let len = socket.recv(&mut buf).await?;
            let response = &buf[..len];
            if is_reply_to(response, msg) {
                return Ok(response.to_vec());
            }
            // Possibly spoofed. Keep waiting for the real one until the timeout.
            debug!("ignoring an upstream reply that does not match the query");
        }
    }

    async fn forward_tcp(&self, query: &[u8], msg: &Message) -> io::Result<Vec<u8>> {
        let mut stream = TcpStream::connect(self.upstream).await?;
        write_frame(&mut stream, query).await?;
        let response = read_frame(&mut stream)
            .await?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        if !is_reply_to(&response, msg) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "reply does not match the query",
            ));
        }
        Ok(response)
    }
}

/// A valid response with the query's ID and the same question.
fn is_reply_to(response: &[u8], query: &Message) -> bool {
    Message::parse(response).is_ok_and(|r| {
        r.header.qr && r.header.id == query.header.id && r.questions == query.questions
    })
}

/// A response with no records and the given rcode, echoing the question.
fn error_reply(query: &Message, rcode: u8) -> Option<Vec<u8>> {
    let reply = Message {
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
    };
    reply.to_bytes().ok()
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
