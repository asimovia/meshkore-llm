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

use super::{unix_now, Runtime};
use futures_util::{ready, Sink, Stream};
use hyverk_pool::identity;
use hyverk_pool::protocol::{LinkPurpose, LINK_PATH};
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

pub struct WsIo {
    ws: Ws,
    rd: Vec<u8>,
    rd_pos: usize,
}

impl WsIo {
    pub fn new(ws: Ws) -> Self {
        Self { ws, rd: Vec::new(), rd_pos: 0 }
    }
}

fn io_err(e: tokio_tungstenite::tungstenite::Error) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, e)
}

impl AsyncRead for WsIo {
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
                    self.rd = b;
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

impl AsyncWrite for WsIo {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        ready!(Pin::new(&mut self.ws).poll_ready(cx)).map_err(io_err)?;
        let n = buf.len().min(MAX_FRAME);
        Pin::new(&mut self.ws).start_send(Message::Binary(buf[..n].to_vec())).map_err(io_err)?;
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

/// Open a link to `to`. Fails when the hub refuses the pair.
pub async fn dial(rt: &Runtime, to: &str, purpose: LinkPurpose, generation: u64) -> io::Result<Ws> {
    let pq = format!("{LINK_PATH}?to={to}&purpose={}&generation={generation}", purpose.as_str());
    connect_signed(rt, &pq).await
}

/// Accept a link the hub offered to this node.
pub async fn accept(rt: &Runtime, stream: &str) -> io::Result<Ws> {
    if !stream.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad stream id"));
    }
    connect_signed(rt, &format!("{LINK_PATH}?accept={stream}")).await
}

/// Copy both ways between a local socket and a link until either closes.
pub async fn splice(mut tcp: TcpStream, ws: Ws) {
    let _ = tcp.set_nodelay(true);
    let mut io = WsIo::new(ws);
    match tokio::io::copy_bidirectional_with_sizes(&mut tcp, &mut io, COPY_BUF, COPY_BUF).await {
        Ok((up, down)) => debug!(up, down, "Link closed"),
        Err(e) => debug!(error = %e, "Link ended"),
    }
}

/// [`splice`] for an RPC link into the local worker, with the head's
/// commands read on the way in so weights the worker already holds are
/// served from its own GGUF (see [`super::seed`]).
pub async fn splice_seeding(tcp: TcpStream, ws: Ws, seeder: Arc<super::seed::Seeder>) {
    use tokio::io::AsyncWriteExt;
    let _ = tcp.set_nodelay(true);
    let (tcp_rd, tcp_wr) = tcp.into_split();
    let (ws_rd, mut ws_wr) = tokio::io::split(WsIo::new(ws));
    let inbound = super::seed::forward_commands(ws_rd, tcp_wr, seeder);
    let outbound = async move {
        let mut tcp_rd = tcp_rd;
        let r = tokio::io::copy(&mut tcp_rd, &mut ws_wr).await;
        let _ = ws_wr.shutdown().await;
        r
    };
    let (inb, out) = tokio::join!(inbound, outbound);
    match (inb, out) {
        (Ok(s), Ok(down)) => debug!(hits = s.hits, seeded = s.seeded_bytes, down, "RPC link closed"),
        (i, o) => debug!(inbound = ?i.err(), outbound = ?o.err(), "RPC link ended"),
    }
}

/// Local TCP port whose connections each become a link to one node.
/// Stops accepting when dropped; open links run until their ends close.
pub struct Forwarder {
    pub addr: std::net::SocketAddr,
    task: JoinHandle<()>,
}

impl Forwarder {
    /// With `direct`, each connection first tries a direct link to that
    /// peer and falls back to the hub link (POOL20).
    pub async fn bind(
        rt: Arc<Runtime>,
        to: String,
        purpose: LinkPurpose,
        generation: u64,
        direct: Option<(Arc<super::p2p::P2p>, iroh::EndpointAddr)>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else { break };
                let (rt, to, direct) = (rt.clone(), to.clone(), direct.clone());
                tokio::spawn(async move {
                    let tcp = match direct {
                        Some((p2p, peer)) => match p2p.carry(tcp, &peer).await {
                            Ok(()) => return,
                            Err(tcp) => tcp,
                        },
                        None => tcp,
                    };
                    match dial(&rt, &to, purpose, generation).await {
                        Ok(ws) => splice(tcp, ws).await,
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

    #[tokio::test]
    async fn splice_carries_bytes_both_ways() {
        let (client, mut server) = ws_pair().await;
        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = local.local_addr().unwrap();
        let mut app = TcpStream::connect(addr).await.unwrap();
        let (tcp, _) = local.accept().await.unwrap();
        let task = tokio::spawn(splice(tcp, client));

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
