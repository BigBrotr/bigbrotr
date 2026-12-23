//! A TCP proxy before a PostgreSQL that goes away: it ends the connections and answers new ones as a server that stops
//! and starts, so a test can say what goes on meanwhile.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// What an `Outage` does with a new connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// It goes on to PostgreSQL.
    Pass,
    /// Closed in the handshake.
    Closed,
    /// The answer of a server that starts, SQLSTATE 57P03.
    Starting,
    /// It stays open, with no answer.
    Silent,
    /// `Silent` for one connection, then `Pass`.
    SilentOnce,
}

/// A listener on 127.0.0.1 that passes the bytes of each connection to its target and back while its answer is `Pass`,
/// the first one.
pub struct Outage {
    addr: SocketAddr,
    answer: watch::Sender<Answer>,
    refused: Arc<AtomicU64>,
}

impl Outage {
    /// Before `target` (`host:port`).
    pub async fn spawn(target: String) -> io::Result<Outage> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let (answer, mut now) = watch::channel(Answer::Pass);
        let refused = Arc::new(AtomicU64::new(0));
        let (next, count) = (answer.clone(), Arc::clone(&refused));
        tokio::spawn(async move {
            let mut silent = Vec::new();
            while let Ok((client, _)) = listener.accept().await {
                // Seen here, so the connection ends at each answer after this one.
                let answer = *now.borrow_and_update();
                match answer {
                    Answer::Pass => {
                        tokio::spawn(pass(client, target.clone(), now.clone()));
                        continue;
                    }
                    Answer::Closed => drop(client),
                    Answer::Starting => starting(client).await,
                    Answer::Silent => silent.push(client),
                    Answer::SilentOnce => {
                        silent.push(client);
                        next.send_replace(Answer::Pass);
                    }
                }
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        Ok(Outage {
            addr,
            answer,
            refused,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The answer to each new connection from here on. It ends every connection that passed.
    pub fn answer(&self, answer: Answer) {
        self.answer.send_replace(answer);
    }

    /// The connections so far that did not pass.
    pub fn refused(&self) -> u64 {
        self.refused.load(Ordering::SeqCst)
    }
}

/// One connection, until a side ends it or the proxy has another answer.
async fn pass(mut client: TcpStream, target: String, mut now: watch::Receiver<Answer>) {
    // A server that refuses: the client sees its connection end.
    let Ok(mut server) = TcpStream::connect(target).await else {
        return;
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
        _ = now.changed() => {}
    }
}

/// The ErrorResponse of a PostgreSQL that starts, after the startup message of the client.
async fn starting(mut client: TcpStream) {
    // 62: its length, without the type.
    const MESSAGE: &[u8] =
        b"E\0\0\0\x3eSFATAL\0VFATAL\0C57P03\0Mthe database system is starting up\0\0";
    let _ = client.read(&mut [0; 1024]).await;
    let _ = client.write_all(MESSAGE).await;
}
