//! A TCP proxy before an engine: it holds one large request, so a test can say what goes on while an answer is late.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// A listener on 127.0.0.1 that passes the bytes of each connection to its target and back.
pub struct Stall {
    addr: SocketAddr,
    held: watch::Receiver<bool>,
    release: watch::Sender<bool>,
}

impl Stall {
    /// Before `target` (`host:port`). Once a client has sent more than `bytes` since the last answer, that request
    /// stops here, with all that the client sends after it, until `release`.
    pub async fn spawn(target: String, bytes: u64) -> io::Result<Stall> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let (hold, held) = watch::channel(false);
        let (release, released) = watch::channel(false);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                // An engine that refuses: the client sees its connection end.
                if let Ok(server) = TcpStream::connect(&target).await {
                    tokio::spawn(pass(client, server, bytes, hold.clone(), released.clone()));
                }
            }
        });
        Ok(Stall {
            addr,
            held,
            release,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Whether a request stopped here and was not released.
    pub fn holds(&self) -> bool {
        *self.held.borrow() && !*self.release.borrow()
    }

    /// Lets the held request go, and every later one.
    pub fn release(&self) {
        self.release.send_replace(true);
    }
}

/// One connection, until either side ends it.
async fn pass(
    mut client: TcpStream,
    mut server: TcpStream,
    bytes: u64,
    hold: watch::Sender<bool>,
    mut released: watch::Receiver<bool>,
) {
    let (mut from_client, mut to_client) = client.split();
    let (mut from_server, mut to_server) = server.split();
    let unanswered = AtomicU64::new(0);
    let answers = async {
        let mut buf = vec![0; 1 << 16];
        while let Ok(n @ 1..) = from_server.read(&mut buf).await {
            unanswered.store(0, Ordering::Relaxed);
            if to_client.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    };
    let requests = async {
        let mut buf = vec![0; 1 << 16];
        while let Ok(n @ 1..) = from_client.read(&mut buf).await {
            let n64 = u64::try_from(n).unwrap_or(u64::MAX);
            if unanswered.fetch_add(n64, Ordering::Relaxed) + n64 > bytes {
                hold.send_replace(true);
                // An error: the test dropped the proxy.
                let _ = released.wait_for(|r| *r).await;
            }
            if to_server.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = answers => {}
        () = requests => {}
    }
}
