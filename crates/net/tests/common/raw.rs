//! A relay whose bytes the test writes as they go on the wire, for the cases of the message limit that the replay
//! relay cannot send: a frame cut or stalled inside its payload, a length that the payload never fills, a message in
//! fragments with a ping between them, an upgrade answer with bare `\n` line ends. tungstenite answers the upgrade, or
//! the test with bare `\n`; after it the relay writes only the bytes of the test, so it never answers a ping by
//! itself, and it reads the frames of the client on the read half alone.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt, Join, Sink};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

use super::actor::hold_clock;

pub(crate) struct Raw {
    pub(crate) addr: SocketAddr,
    listener: TcpListener,
}

impl Raw {
    pub(crate) async fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self {
            addr: listener.local_addr().unwrap(),
            listener,
        }
    }

    /// The next connection, upgraded.
    pub(crate) async fn accept(&self) -> Conn {
        let (tcp, _) = self.listener.accept().await.unwrap();
        // No Nagle delay: a delayed segment waits on a kernel timer of the wall clock, which a paused clock does not
        // see (common::tap).
        tcp.set_nodelay(true).unwrap();
        // The client writes nothing after its request before the answer, so the upgrade holds no byte of a frame.
        let tcp = tokio_tungstenite::accept_async(tcp)
            .await
            .unwrap()
            .into_inner();
        Conn::of(tcp).await
    }

    /// The next connection, its upgrade answered with bare `\n` line ends, which httparse, and so tungstenite, takes.
    pub(crate) async fn accept_bare_lf(&self) -> Conn {
        let (mut tcp, _) = self.listener.accept().await.unwrap();
        tcp.set_nodelay(true).unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(tcp.read_u8().await.unwrap());
        }
        let request = String::from_utf8(request).unwrap();
        let key = request
            .lines()
            .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
            .unwrap();
        let answer = format!(
            "HTTP/1.1 101 Switching Protocols\nUpgrade: websocket\nConnection: Upgrade\nSec-WebSocket-Accept: {}\n\n",
            derive_accept_key(key.as_bytes())
        );
        tcp.write_all(answer.as_bytes()).await.unwrap();
        Conn::of(tcp).await
    }
}

/// One upgraded connection of the relay.
pub(crate) struct Conn {
    /// The frames of the client; what tungstenite would answer goes to a sink.
    read: WebSocketStream<Join<OwnedReadHalf, Sink>>,
    pub(crate) write: OwnedWriteHalf,
}

impl Conn {
    async fn of(tcp: TcpStream) -> Self {
        let (read, write) = tcp.into_split();
        let read = WebSocketStream::from_raw_socket(
            tokio::io::join(read, tokio::io::sink()),
            Role::Server,
            None,
        )
        .await;
        Conn { read, write }
    }

    /// The next message of the client; `None` at the end of the socket.
    pub(crate) async fn next(&mut self) -> Option<Message> {
        self.read.next().await.and_then(Result::ok)
    }

    /// The `REQ` of the live subscription, answered with its `EOSE`.
    pub(crate) async fn subscribe(&mut self) {
        let Some(Message::Text(req)) = self.next().await else {
            panic!("want the live REQ");
        };
        assert!(req.starts_with(r#"["REQ","live","#), "{req}");
        self.send(&frame(true, 1, br#"["EOSE","live"]"#)).await;
    }

    /// The clock is held: a write larger than the buffers of the socket waits for its reader in real time.
    pub(crate) async fn send(&mut self, bytes: &[u8]) {
        let _clock = hold_clock();
        self.write.write_all(bytes).await.unwrap();
    }
}

/// The header of an unmasked frame of a server (RFC 6455, section 5.2), its length in the shortest form; a length
/// above 63 bits too, which no payload fills.
pub(crate) fn header(fin: bool, opcode: u8, len: u64) -> Vec<u8> {
    let mut h = vec![if fin { 0x80 | opcode } else { opcode }];
    match len {
        0..=125 => h.push(u8::try_from(len).unwrap()),
        126..=65_535 => {
            h.push(126);
            h.extend_from_slice(&u16::try_from(len).unwrap().to_be_bytes());
        }
        _ => {
            h.push(127);
            h.extend_from_slice(&len.to_be_bytes());
        }
    }
    h
}

pub(crate) fn frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = header(fin, opcode, u64::try_from(payload.len()).unwrap());
    f.extend_from_slice(payload);
    f
}

/// `["EVENT","live",<event>]` of exactly `len` bytes: the content of `event` filled with `x`.
pub(crate) fn event_message(mut event: bigbrotr_core::Event, len: usize) -> Vec<u8> {
    event.content.clear();
    let empty = live_event(&event).len();
    event.content = "x".repeat(len.checked_sub(empty).expect("room for the envelope"));
    let m = live_event(&event);
    assert_eq!(m.len(), len);
    m
}

/// `["EVENT","live",<event>]` of `event` as it is.
pub(crate) fn live_event(event: &bigbrotr_core::Event) -> Vec<u8> {
    let mut m = br#"["EVENT","live","#.to_vec();
    m.extend_from_slice(&event.to_json());
    m.push(b']');
    m
}

/// The number of `key` in the filter of a request.
pub(crate) fn number(request: &str, key: &str) -> Option<u64> {
    let (_, value) = request.split_once(&format!(r#""{key}":"#))?;
    value.split([',', '}']).next()?.parse().ok()
}
