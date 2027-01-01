#![allow(clippy::unwrap_used, clippy::panic)]

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

/// One request that the receiver got.
#[derive(Debug)]
pub(crate) struct Got {
    pub(crate) method: String,
    pub(crate) body: Vec<u8>,
}

/// How the receiver answers each request.
#[derive(Clone)]
pub(crate) enum Answering {
    Status(u16),
    /// Reads the request and never answers.
    Never,
    /// 503 to the first `n` requests, then 200.
    FailFirst(usize),
}

/// A day: the wait for an answer of a local receiver in a test, which waits for the answer, never for a time.
const NO_BOUND: Duration = Duration::from_secs(86_400);

/// A local HTTP/1 receiver on a port of its own: each request it reads goes to the channel. The URL has a secret in
/// its path and query, as a webhook URL does.
pub(crate) async fn receiver(answering: Answering) -> (Uri, mpsc::UnboundedReceiver<Got>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::unbounded_channel();
    let read = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let tx = tx.clone();
            let answering = answering.clone();
            let read = Arc::clone(&read);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0_u8; 4096];
                let (head, length) = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0, "the request ended early");
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(str::to_owned)
                            })
                            .map_or(0, |n| n.trim().parse::<usize>().unwrap());
                        buf.drain(..end + 4);
                        break (head, length);
                    }
                };
                while buf.len() < length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                let mut first = head.lines().next().unwrap().split(' ');
                let _ = tx.send(Got {
                    method: first.next().unwrap().to_owned(),
                    body: buf,
                });
                let index = read.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let code = match answering {
                    Answering::Status(code) => code,
                    Answering::Never => std::future::pending().await,
                    Answering::FailFirst(n) => {
                        if index < n {
                            503
                        } else {
                            200
                        }
                    }
                };
                let answer =
                    format!("HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                socket.write_all(answer.as_bytes()).await.unwrap();
            });
        }
    });
    let url = format!("http://127.0.0.1:{port}/hook/secret-path-7f3a?token=secret-query-9c1e")
        .parse()
        .unwrap();
    (url, rx)
}

/// Nothing waits to go out and no post is on its way.
pub(crate) fn idle(c: &Courier) -> bool {
    c.queue.is_empty() && c.in_flight.is_empty()
}

/// No request is on its way; a post that failed can wait for its next attempt.
pub(crate) fn all_answered(c: &Courier) -> bool {
    c.in_flight.is_empty()
}

/// A courier with `notify` and `heartbeat` as its targets.
pub(crate) fn courier(notify: Option<Uri>, heartbeat: Option<Uri>) -> Courier {
    sending(Notify::Action, notify, heartbeat)
}

/// The same with `[alerts] notify = "all"`.
pub(crate) fn courier_of_all(notify: Option<Uri>, heartbeat: Option<Uri>) -> Courier {
    sending(Notify::All, notify, heartbeat)
}

fn sending(sends: Notify, notify: Option<Uri>, heartbeat: Option<Uri>) -> Courier {
    let targets = Targets {
        notify: notify.map(|url| Target { name: NOTIFY, url }),
        heartbeat: heartbeat.map(|url| Target {
            name: HEARTBEAT,
            url,
        }),
    };
    Courier::new(
        targets,
        "attic".to_owned(),
        sends,
        NO_BOUND,
        AlertMetrics::default(),
    )
    .unwrap()
}
