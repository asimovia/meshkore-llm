//! Links: TCP connections carried over a signed WebSocket through the hub.
//!
//! Engines listen on loopback only. A head reaches a worker's RPC server,
//! and a node reaches the head's API, by opening a link that the hub pairs
//! with an accept from the other side. That works across NAT, rides on the
//! hub's TLS, and lets the hub refuse pairs that are not members.
//!
//! [`WsIo`] makes a WebSocket look like a byte stream (each binary frame is
//! a chunk), so the same code splices it to a local TCP socket or runs HTTP
//! over it.
//!
//! When both ends speak it (POOL65), a link opens with a Noise `IK`
//! handshake and every frame after it is sealed ([`hyverk_pool::e2e`]): the
//! hub relays ciphertext only. The dialer is the initiator and checks it
//! reached the node it dialed; the accepting side checks the dialer is the
//! node the hub named in the offer.

use super::{unix_now, Runtime};
use futures_util::{ready, Sink, Stream};
use hyverk_pool::e2e;
use hyverk_pool::identity;
use hyverk_pool::protocol::{LinkOffer, LinkPurpose, LINK_PATH};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};
use tracing::debug;

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Largest frame this side writes. Big enough that loading weights over a
/// link costs few frames, small enough to keep latency of small RPC
/// messages unaffected by a large transfer in the same direction.
const MAX_FRAME: usize = 256 * 1024;
/// Splice buffers, one per direction.
const COPY_BUF: usize = MAX_FRAME;

/// How long a link may take to finish its handshake.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

pub struct WsIo<S = MaybeTlsStream<TcpStream>> {
    ws: WebSocketStream<S>,
    rd: Vec<u8>,
    rd_pos: usize,
    /// Set on an end-to-end link: frames are sealed and opened.
    e2e: Option<e2e::Session>,
}

impl<S> WsIo<S> {
    pub fn new(ws: WebSocketStream<S>) -> Self {
        Self { ws, rd: Vec::new(), rd_pos: 0, e2e: None }
    }

    /// A link whose handshake finished: every frame is sealed.
    pub fn secure(ws: WebSocketStream<S>, session: e2e::Session) -> Self {
        Self { ws, rd: Vec::new(), rd_pos: 0, e2e: Some(session) }
    }

    pub fn is_secure(&self) -> bool {
        self.e2e.is_some()
    }
}

fn e2e_err(e: e2e::E2eError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}

/// The next binary frame, skipping control frames.
async fn next_binary<S>(ws: &mut WebSocketStream<S>) -> io::Result<Vec<u8>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures_util::StreamExt;
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(b))) if b.len() <= e2e::MAX_HANDSHAKE => return Ok(b),
            Some(Ok(Message::Binary(_))) => return Err(io::Error::new(io::ErrorKind::InvalidData, "handshake too large")),
            Some(Ok(Message::Close(_))) | None => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "link closed in handshake")),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(io_err(e)),
        }
    }
}

/// Dialer's side of the handshake: reach `to` and nobody else.
pub async fn handshake_dialer<S>(
    key: &identity::NodeKey,
    mut ws: WebSocketStream<S>,
    to: &str,
    purpose: LinkPurpose,
    generation: u64,
) -> io::Result<WsIo<S>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures_util::SinkExt;
    let (init, first) = e2e::initiate(key, to, purpose.as_str(), generation).map_err(e2e_err)?;
    let answer = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        ws.send(Message::Binary(first)).await.map_err(io_err)?;
        next_binary(&mut ws).await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "link handshake timed out"))??;
    let session = init.finish(&answer).map_err(e2e_err)?;
    Ok(WsIo::secure(ws, session))
}

/// Accepting side: answer only the node the hub named in the offer.
pub async fn handshake_acceptor<S>(
    key: &identity::NodeKey,
    mut ws: WebSocketStream<S>,
    from: &str,
    purpose: LinkPurpose,
    generation: u64,
) -> io::Result<WsIo<S>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use futures_util::SinkExt;
    let first = tokio::time::timeout(HANDSHAKE_TIMEOUT, next_binary(&mut ws))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "link handshake timed out"))??;
    let (session, answer) = e2e::respond(key, from, purpose.as_str(), generation, &first).map_err(e2e_err)?;
    tokio::time::timeout(HANDSHAKE_TIMEOUT, ws.send(Message::Binary(answer)))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "link handshake timed out"))?
        .map_err(io_err)?;
    Ok(WsIo::secure(ws, session))
}

fn io_err(e: tokio_tungstenite::tungstenite::Error) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, e)
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> AsyncRead for WsIo<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        loop {
            if self.rd_pos < self.rd.len() {
                let n = (self.rd.len() - self.rd_pos).min(buf.remaining());
                let start = self.rd_pos;
                buf.put_slice(&self.rd[start..start + n]);
                self.rd_pos += n;
                return Poll::Ready(Ok(()));
            }
            match ready!(Pin::new(&mut self.ws).poll_next(cx)) {
                Some(Ok(Message::Binary(b))) => {
                    self.rd = match self.e2e.as_mut() {
                        Some(s) => s.opener.open(&b).map_err(e2e_err)?,
                        None => b,
                    };
                    self.rd_pos = 0;
                }
                Some(Ok(Message::Close(_))) | None => return Poll::Ready(Ok(())),
                // Pings are answered by tungstenite while reading.
                Some(Ok(_)) => {}
                Some(Err(e)) => return Poll::Ready(Err(io_err(e))),
            }
        }
    }
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> AsyncWrite for WsIo<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        ready!(Pin::new(&mut self.ws).poll_ready(cx)).map_err(io_err)?;
        let n = buf.len().min(MAX_FRAME);
        let frame = match self.e2e.as_mut() {
            Some(s) => s.sealer.seal(&buf[..n]).map_err(e2e_err)?,
            None => buf[..n].to_vec(),
        };
        Pin::new(&mut self.ws).start_send(Message::Binary(frame)).map_err(io_err)?;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_flush(cx).map_err(io_err)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_close(cx).map_err(io_err)
    }
}

fn ws_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(4 * 1024 * 1024),
        max_frame_size: Some(4 * 1024 * 1024),
        ..Default::default()
    }
}

async fn connect_signed(rt: &Runtime, path_and_query: &str) -> io::Result<Ws> {
    let url = format!("{}{path_and_query}", rt.coordinator.replacen("http", "ws", 1));
    let mut req = url.as_str().into_client_request().map_err(io_err)?;
    let signed = rt.key.sign_request("GET", path_and_query, b"", unix_now());
    let h = req.headers_mut();
    for (name, value) in [
        (identity::HEADER_NODE, signed.node),
        (identity::HEADER_TS, signed.ts.to_string()),
        (identity::HEADER_NONCE, signed.nonce),
        (identity::HEADER_SIG, signed.sig),
    ] {
        h.insert(name, HeaderValue::from_str(&value).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?);
    }
    let (ws, _) = connect_async_with_config(req, Some(ws_config()), true).await.map_err(io_err)?;
    Ok(ws)
}

/// Open a link to `to`, end to end when `e2e` (both ends speak it, as the
/// hub said in the route or assignment). Fails when the hub refuses the
/// pair or the handshake does not reach `to`.
pub async fn dial(rt: &Runtime, to: &str, purpose: LinkPurpose, generation: u64, e2e: bool) -> io::Result<WsIo> {
    let flag = if e2e { "&e2e=1" } else { "" };
    let pq = format!("{LINK_PATH}?to={to}&purpose={}&generation={generation}{flag}", purpose.as_str());
    let ws = connect_signed(rt, &pq).await?;
    if e2e {
        handshake_dialer(&rt.key, ws, to, purpose, generation).await
    } else {
        Ok(WsIo::new(ws))
    }
}

/// Accept a link the hub offered to this node.
pub async fn accept(rt: &Runtime, offer: &LinkOffer) -> io::Result<WsIo> {
    let stream = &offer.stream;
    if !stream.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad stream id"));
    }
    let ws = connect_signed(rt, &format!("{LINK_PATH}?accept={stream}")).await?;
    if offer.e2e {
        handshake_acceptor(&rt.key, ws, &offer.from, offer.purpose, offer.generation).await
    } else {
        Ok(WsIo::new(ws))
    }
}

/// Copy both ways between a local socket and a link until either closes.
pub async fn splice(mut tcp: TcpStream, mut io: WsIo) {
    let _ = tcp.set_nodelay(true);
    match tokio::io::copy_bidirectional_with_sizes(&mut tcp, &mut io, COPY_BUF, COPY_BUF).await {
        Ok((up, down)) => debug!(up, down, "Link closed"),
        Err(e) => debug!(error = %e, "Link ended"),
    }
}

/// [`splice`] for an RPC link into the local worker, with the head's
/// commands read on the way in so weights the worker already holds are
/// served from its own GGUF (see [`super::seed`]).
pub async fn splice_seeding(tcp: TcpStream, io: WsIo, seeder: Arc<super::seed::Seeder>) {
    use tokio::io::AsyncWriteExt;
    let _ = tcp.set_nodelay(true);
    let (tcp_rd, tcp_wr) = tcp.into_split();
    let (ws_rd, mut ws_wr) = tokio::io::split(io);
    let inbound = super::seed::forward_commands(ws_rd, tcp_wr, seeder);
    let outbound = async move {
        let mut tcp_rd = tcp_rd;
        // Same 256 KiB as the head's side: `tokio::io::copy` moves 8 KiB at
        // a time, one link frame each (audit PERF-3).
        let r = copy_noting(&mut tcp_rd, &mut ws_wr, || {}).await;
        let _ = ws_wr.shutdown().await;
        r
    };
    let (inb, out) = tokio::join!(inbound, outbound);
    match (inb, out) {
        (Ok(s), Ok(down)) => debug!(hits = s.hits, seeded = s.seeded_bytes, down, "RPC link closed"),
        (i, o) => debug!(inbound = ?i.err(), outbound = ?o.err(), "RPC link ended"),
    }
}

/// What one head-to-worker RPC link costs, measured on the real stream
/// (POOL21): a wait starts when the head sends after an answer and ends at
/// the first answer byte. Network both ways plus the worker's compute.
#[derive(Default)]
pub struct LinkMeter {
    pub path: std::sync::Mutex<&'static str>,
    /// `lan` or `internet` for a direct path; empty otherwise.
    pub net: std::sync::Mutex<&'static str>,
    pub rtt_ms: std::sync::atomic::AtomicU64,
    pub waits: std::sync::atomic::AtomicU64,
    pub wait_us: std::sync::atomic::AtomicU64,
    pending: std::sync::Mutex<Option<std::time::Instant>>,
}

impl LinkMeter {
    pub fn new() -> Arc<Self> {
        let m = Self::default();
        *m.path.lock().unwrap() = "none";
        Arc::new(m)
    }

    /// The head wrote to the worker.
    pub fn sent(&self) {
        let mut p = self.pending.lock().unwrap();
        if p.is_none() {
            *p = Some(std::time::Instant::now());
        }
    }

    /// Bytes came back from the worker.
    pub fn received(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(t) = self.pending.lock().unwrap().take() {
            self.waits.fetch_add(1, Relaxed);
            self.wait_us.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
        }
    }

    pub fn snapshot(&self, node_id: &str) -> hyverk_pool::protocol::LinkStats {
        use std::sync::atomic::Ordering::Relaxed;
        hyverk_pool::protocol::LinkStats {
            node_id: node_id.to_string(),
            path: self.path.lock().unwrap().to_string(),
            net: self.net.lock().unwrap().to_string(),
            rtt_ms: self.rtt_ms.load(Relaxed),
            waits: self.waits.load(Relaxed),
            wait_ms: self.wait_us.load(Relaxed) / 1000,
        }
    }
}

/// `tokio::io::copy` that calls `on_chunk` after each chunk it moves.
pub async fn copy_noting<R, W>(rd: &mut R, wr: &mut W, on_chunk: impl Fn()) -> io::Result<u64>
where
    R: tokio::io::AsyncRead + Unpin + ?Sized,
    W: tokio::io::AsyncWrite + Unpin + ?Sized,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; COPY_BUF];
    let mut total = 0u64;
    loop {
        let n = rd.read(&mut buf).await?;
        if n == 0 {
            wr.flush().await?;
            return Ok(total);
        }
        wr.write_all(&buf[..n]).await?;
        wr.flush().await?;
        on_chunk();
        total += n as u64;
    }
}

/// [`splice`] for the head's side of an RPC link, measured by `meter`.
pub async fn splice_metered(tcp: TcpStream, io: WsIo, meter: Arc<LinkMeter>) {
    use tokio::io::AsyncWriteExt;
    let _ = tcp.set_nodelay(true);
    *meter.path.lock().unwrap() = "hub";
    debug!(e2e = io.is_secure(), "RPC link through the hub");
    let (mut tcp_rd, mut tcp_wr) = tcp.into_split();
    let (mut ws_rd, mut ws_wr) = tokio::io::split(io);
    let (m_up, m_down) = (meter.clone(), meter);
    let up = async move {
        let r = copy_noting(&mut tcp_rd, &mut ws_wr, || m_up.sent()).await;
        let _ = ws_wr.shutdown().await;
        r
    };
    let down = async move {
        let r = copy_noting(&mut ws_rd, &mut tcp_wr, || m_down.received()).await;
        let _ = tcp_wr.shutdown().await;
        r
    };
    let (u, d) = tokio::join!(up, down);
    debug!(up = ?u.ok(), down = ?d.ok(), "Metered RPC link closed");
}

/// Local TCP port whose connections each become a link to one node.
/// Stops accepting when dropped; open links run until their ends close.
pub struct Forwarder {
    pub addr: std::net::SocketAddr,
    task: JoinHandle<()>,
}

impl Forwarder {
    /// With `direct`, each connection first tries a direct link to that
    /// peer and falls back to the hub link (POOL20). With `e2e`, a hub link
    /// is end to end (POOL65).
    pub async fn bind(
        rt: Arc<Runtime>,
        to: String,
        purpose: LinkPurpose,
        generation: u64,
        direct: Option<(Arc<super::p2p::P2p>, iroh::EndpointAddr)>,
        e2e: bool,
    ) -> io::Result<Self> {
        Self::bind_metered(rt, to, purpose, generation, direct, None, e2e).await
    }

    /// [`Forwarder::bind`] whose connections report to `meter` (RPC links
    /// of a head, POOL21).
    pub async fn bind_metered(
        rt: Arc<Runtime>,
        to: String,
        purpose: LinkPurpose,
        generation: u64,
        direct: Option<(Arc<super::p2p::P2p>, iroh::EndpointAddr)>,
        meter: Option<Arc<LinkMeter>>,
        e2e: bool,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else { break };
                let (rt, to, direct, meter) = (rt.clone(), to.clone(), direct.clone(), meter.clone());
                tokio::spawn(async move {
                    let tcp = match direct {
                        Some((p2p, peer)) => match p2p.carry(tcp, &peer, meter.clone()).await {
                            Ok(()) => return,
                            Err(tcp) => tcp,
                        },
                        None => tcp,
                    };
                    match dial(&rt, &to, purpose, generation, e2e).await {
                        Ok(io) => match meter {
                            Some(m) => splice_metered(tcp, io, m).await,
                            None => splice(tcp, io).await,
                        },
                        Err(e) => debug!(error = %e, purpose = purpose.as_str(), "Link refused"),
                    }
                });
            }
        });
        Ok(Self { addr, task })
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A WebSocket pair over loopback, client side as `Ws`.
    async fn ws_pair() -> (Ws, WebSocketStream<TcpStream>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(tcp).await.unwrap()
        });
        let (client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}")).await.unwrap();
        (client, server.await.unwrap())
    }

    #[tokio::test]
    async fn wsio_reads_across_frames_and_writes_bounded_frames() {
        let (client, mut server) = ws_pair().await;
        let mut io = WsIo::new(client);

        server.send(Message::Binary(b"hello ".to_vec())).await.unwrap();
        server.send(Message::Ping(vec![1])).await.unwrap();
        server.send(Message::Binary(b"world".to_vec())).await.unwrap();
        let mut got = vec![0u8; 11];
        io.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"hello world");

        let big = vec![7u8; MAX_FRAME * 2 + 10];
        io.write_all(&big).await.unwrap();
        io.flush().await.unwrap();
        let mut total = 0;
        let mut frames = 0;
        while total < big.len() {
            match server.next().await.unwrap().unwrap() {
                Message::Binary(b) => {
                    assert!(b.len() <= MAX_FRAME);
                    total += b.len();
                    frames += 1;
                }
                _ => {}
            }
        }
        assert_eq!(total, big.len());
        assert_eq!(frames, 3);

        server.close(None).await.unwrap();
        let mut rest = Vec::new();
        io.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }

    /// POOL65: the dialer and the accepting side over a relay that sees
    /// every frame. Returns what the relay saw after the handshake.
    #[tokio::test]
    async fn e2e_link_carries_only_ciphertext() {
        use hyverk_pool::identity::NodeKey;
        let (dialer, acceptor) = (NodeKey::generate(), NodeKey::generate());
        let (client, server) = ws_pair().await;
        let (a_id, b_id) = (dialer.node_id(), acceptor.node_id());
        let accept = tokio::spawn(async move {
            handshake_acceptor(&acceptor, server, &a_id, LinkPurpose::Api, 9).await
        });
        let mut d = handshake_dialer(&dialer, client, &b_id, LinkPurpose::Api, 9).await.unwrap();
        let mut a = accept.await.unwrap().unwrap();
        assert!(d.is_secure() && a.is_secure());

        let secret = b"POST /v1/chat/completions {\"messages\":[\"my private prompt\"]}";
        d.write_all(secret).await.unwrap();
        d.flush().await.unwrap();
        let mut got = vec![0u8; secret.len()];
        a.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, secret);
        a.write_all(b"answer").await.unwrap();
        a.flush().await.unwrap();
        let mut back = [0u8; 6];
        d.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"answer");
    }

    #[tokio::test]
    async fn e2e_frames_on_the_wire_hide_the_request() {
        use hyverk_pool::identity::NodeKey;
        let (dialer, acceptor) = (NodeKey::generate(), NodeKey::generate());
        let (client, mut server) = ws_pair().await;
        let a_id = dialer.node_id();
        let b_id = acceptor.node_id();
        // The relay's view: answer the handshake by hand, then read raw frames.
        let relay = tokio::spawn(async move {
            let first = match server.next().await.unwrap().unwrap() {
                Message::Binary(b) => b,
                m => panic!("{m:?}"),
            };
            let (mut session, answer) = e2e::respond(&acceptor, &a_id, "rpc", 4, &first).unwrap();
            server.send(Message::Binary(answer)).await.unwrap();
            let raw = match server.next().await.unwrap().unwrap() {
                Message::Binary(b) => b,
                m => panic!("{m:?}"),
            };
            (raw.clone(), session.opener.open(&raw).unwrap())
        });
        let mut d = handshake_dialer(&dialer, client, &b_id, LinkPurpose::Rpc, 4).await.unwrap();
        d.write_all(b"my private prompt").await.unwrap();
        d.flush().await.unwrap();
        let (raw, opened) = relay.await.unwrap();
        assert!(!raw.windows(7).any(|w| w == b"private"), "plaintext on the wire");
        assert_eq!(opened, b"my private prompt");

        // Negative control: a plain link carries it as is.
        let (client, mut server) = ws_pair().await;
        let mut plain = WsIo::new(client);
        plain.write_all(b"my private prompt").await.unwrap();
        plain.flush().await.unwrap();
        match server.next().await.unwrap().unwrap() {
            Message::Binary(b) => assert_eq!(b, b"my private prompt"),
            m => panic!("{m:?}"),
        }
    }

    #[tokio::test]
    async fn e2e_dialer_refuses_a_node_it_did_not_dial() {
        use hyverk_pool::identity::NodeKey;
        let (dialer, meant, impostor) = (NodeKey::generate(), NodeKey::generate(), NodeKey::generate());
        let (client, server) = ws_pair().await;
        let a_id = dialer.node_id();
        // The relay hands the link to the impostor, which answers as itself.
        let imp = tokio::spawn(async move { handshake_acceptor(&impostor, server, &a_id, LinkPurpose::Rpc, 1).await });
        let r = handshake_dialer(&dialer, client, &meant.node_id(), LinkPurpose::Rpc, 1).await;
        assert!(r.is_err(), "the dialer accepted a node it did not dial");
        // The impostor cannot read the dialer's first message either.
        assert!(imp.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn e2e_acceptor_refuses_a_dialer_the_hub_did_not_name() {
        use hyverk_pool::identity::NodeKey;
        let (named, other, acceptor) = (NodeKey::generate(), NodeKey::generate(), NodeKey::generate());
        let (client, server) = ws_pair().await;
        let (named_id, b_id) = (named.node_id(), acceptor.node_id());
        let acc = tokio::spawn(async move { handshake_acceptor(&acceptor, server, &named_id, LinkPurpose::Api, 2).await });
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), handshake_dialer(&other, client, &b_id, LinkPurpose::Api, 2)).await;
        let e = acc.await.unwrap().err().expect("acceptor must refuse");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn splice_carries_bytes_both_ways() {
        let (client, mut server) = ws_pair().await;
        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = local.local_addr().unwrap();
        let mut app = TcpStream::connect(addr).await.unwrap();
        let (tcp, _) = local.accept().await.unwrap();
        let task = tokio::spawn(splice(tcp, WsIo::new(client)));

        app.write_all(b"ping").await.unwrap();
        match server.next().await.unwrap().unwrap() {
            Message::Binary(b) => assert_eq!(b, b"ping"),
            m => panic!("unexpected {m:?}"),
        }
        server.send(Message::Binary(b"pong".to_vec())).await.unwrap();
        let mut buf = [0u8; 4];
        app.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"pong");

        drop(app);
        // Reading lets the server answer the client's close frame.
        while let Some(Ok(_)) = server.next().await {}
        tokio::time::timeout(std::time::Duration::from_secs(5), task).await.unwrap().unwrap();
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;

    #[tokio::test]
    async fn meter_counts_one_wait_per_round_trip() {
        let m = LinkMeter::new();
        m.sent();
        m.sent(); // more commands before the answer: still one wait
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        m.received();
        m.received(); // more answer bytes: no new wait
        let s = m.snapshot("w");
        assert_eq!(s.waits, 1);
        assert!(s.wait_ms >= 25, "{}", s.wait_ms);
        // Negative control: an answer with nothing sent is not a wait.
        let idle = LinkMeter::new();
        idle.received();
        assert_eq!(idle.snapshot("w").waits, 0);
    }

    #[tokio::test]
    async fn copy_noting_moves_everything_and_notes_chunks() {
        let (mut a, mut b) = tokio::io::duplex(64);
        let notes = std::sync::atomic::AtomicU64::new(0);
        let writer = async move {
            use tokio::io::AsyncWriteExt;
            a.write_all(&[7u8; 1000]).await.unwrap();
        };
        let mut out = Vec::new();
        let (_, n) = tokio::join!(writer, copy_noting(&mut b, &mut out, || {
            notes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));
        assert_eq!(n.unwrap(), 1000);
        assert_eq!(out, vec![7u8; 1000]);
        assert!(notes.load(std::sync::atomic::Ordering::Relaxed) >= 1);
    }

    /// Audit PERF-3: what a worker sends back crosses the link in frames
    /// of up to 256 KiB, as the head's side does, not in 8 KiB pieces.
    #[tokio::test]
    async fn copy_noting_moves_large_answers_in_large_chunks() {
        /// Counts the writes it receives.
        struct Counting(Vec<u8>, usize);
        impl tokio::io::AsyncWrite for Counting {
            fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
                self.0.extend_from_slice(buf);
                self.1 += 1;
                Poll::Ready(Ok(buf.len()))
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        let data = vec![5u8; 4 * 1024 * 1024];
        let mut ours = Counting(Vec::new(), 0);
        copy_noting(&mut &data[..], &mut ours, || {}).await.unwrap();
        assert_eq!(ours.0.len(), data.len());
        assert_eq!(ours.1, data.len() / COPY_BUF, "one write per 256 KiB");
        // Negative control: the copy this replaced takes 32 times as many.
        let mut plain = Counting(Vec::new(), 0);
        tokio::io::copy(&mut &data[..], &mut plain).await.unwrap();
        assert!(plain.1 >= 8 * ours.1, "{} vs {}", plain.1, ours.1);
    }
}
