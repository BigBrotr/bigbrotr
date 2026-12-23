//! A WebSocket front of a replay relay for what no replay mode does: the test reads each text message of the role on its
//! way to the relay and changes it, answers it or closes the socket. The unit tests of `collect::history` use it by
//! `#[path]`: it opens a socket, and in `src` only the dial does (`bigbrotr-net::dial only_dial_opens_sockets`). The
//! tap of the net tests reads WebSockets by two crates that this one does not depend on.

use std::net::{Ipv4Addr, SocketAddr};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// What a front makes of a text message of the role.
pub(crate) enum Up {
    /// This text goes to the relay.
    Pass(String),
    /// Nothing goes to the relay: the role gets this text.
    Answer(String),
    /// The socket of the role closes.
    Close,
}

/// The port of a WebSocket front of the relay at `relay`: each text message of the role goes through `up`, every other
/// frame of both passes as it is. It ends a socket when its other side ends, and refuses one while the relay is down.
pub(crate) async fn front(
    relay: SocketAddr,
    up: impl Fn(&str) -> Up + Clone + Send + Sync + 'static,
) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((role, _)) = listener.accept().await {
            let up = up.clone();
            tokio::spawn(async move {
                if let Ok(relay) = TcpStream::connect(relay).await {
                    between(role, relay, up).await;
                }
            });
        }
    });
    port
}

/// `text` is a request by id. Not every text with the hex of an id is one: a small `NEG-MSG` lists its ids.
pub(crate) fn by_id(text: &str) -> bool {
    text.starts_with(r#"["REQ""#) && text.contains(r#""ids":["#)
}

/// The `CLOSED` with `why` to the request `text`.
pub(crate) fn closed(text: &str, why: &str) -> Up {
    let sub = text.split('"').nth(3).unwrap();
    Up::Answer(format!(r#"["CLOSED","{sub}","{why}"]"#))
}

async fn between(role: TcpStream, relay: TcpStream, up: impl Fn(&str) -> Up) {
    let (mut from_role, mut to_role) = role.into_split();
    let (mut from_relay, mut to_relay) = relay.into_split();
    let _ = to_relay.write_all(&http_head(&mut from_role).await).await;
    let _ = to_role.write_all(&http_head(&mut from_relay).await).await;
    let (frames, mut queue) = mpsc::unbounded_channel();
    let answers = frames.clone();
    let asks = async {
        while let Some((first, bytes)) = frame(&mut from_role).await {
            let bytes = match std::str::from_utf8(&bytes) {
                Ok(text) if first == TEXT => match up(text) {
                    Up::Pass(text) => text.into_bytes(),
                    Up::Answer(text) => {
                        let _ = answers.send((TEXT, text.into_bytes()));
                        continue;
                    }
                    Up::Close => return,
                },
                _ => bytes,
            };
            let _ = to_relay.write_all(&framed(first, 0x80, &bytes)).await;
        }
    };
    let serves = async {
        while let Some(f) = frame(&mut from_relay).await {
            let _ = frames.send(f);
        }
    };
    let writes = async {
        while let Some((first, bytes)) = queue.recv().await {
            let _ = to_role.write_all(&framed(first, 0, &bytes)).await;
        }
    };
    tokio::select! {
        () = asks => {}
        () = serves => {}
        () = writes => {}
    }
}

/// The first byte of a text message in one frame (RFC 6455, section 5.2).
const TEXT: u8 = 0x81;

/// The request or the answer of an upgrade, up to its empty line.
async fn http_head(from: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match from.read_u8().await {
            Ok(b) => head.push(b),
            Err(_) => break,
        }
    }
    head
}

/// The next frame: its first byte and its payload, unmasked.
async fn frame(from: &mut (impl AsyncRead + Unpin)) -> Option<(u8, Vec<u8>)> {
    let first = from.read_u8().await.ok()?;
    let second = from.read_u8().await.ok()?;
    let length = match second & 0x7f {
        126 => u64::from(from.read_u16().await.ok()?),
        127 => from.read_u64().await.ok()?,
        n => u64::from(n),
    };
    let mut mask = [0; 4];
    if second & 0x80 != 0 {
        from.read_exact(&mut mask).await.ok()?;
    }
    let mut bytes = vec![0; usize::try_from(length).unwrap()];
    from.read_exact(&mut bytes).await.ok()?;
    for (b, m) in bytes.iter_mut().zip(mask.iter().cycle()) {
        *b ^= m;
    }
    Some((first, bytes))
}

/// The frame of `bytes`; `masked` is 0x80 for one of a client, with a key of zeros, which changes no byte.
fn framed(first: u8, masked: u8, bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    match (u8::try_from(bytes.len()), u16::try_from(bytes.len())) {
        (Ok(n), _) if n < 126 => out.push(masked | n),
        (_, Ok(n)) => {
            out.push(masked | 126);
            out.extend(n.to_be_bytes());
        }
        _ => {
            out.push(masked | 127);
            out.extend(u64::try_from(bytes.len()).unwrap().to_be_bytes());
        }
    }
    if masked != 0 {
        out.extend([0; 4]);
    }
    out.extend(bytes);
    out
}
