//! The SOCKS5 server of the tests (RFC 1928), on a real loopback socket: it logs the greeting and the request of each
//! connection as the client wrote them, then forwards the connection to one address or plays a proxy that fails. It
//! shares no code with the client under test.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

/// The answer to a greeting that offers "no authentication": version 5, method 0.
pub(crate) const NO_AUTH: &[u8] = &[5, 0];
/// The answer to a `CONNECT` that succeeded: version 5, reply 0, reserved, the IPv4 address 0.0.0.0 and port 0.
pub(crate) const CONNECTED: &[u8] = &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0];

/// What the proxy does with each connection: what it writes after the greeting, what it writes after the request
/// (`None`: it reads no request), and then `then`.
#[derive(Clone)]
pub(crate) struct Play {
    pub(crate) greeting: Vec<u8>,
    pub(crate) reply: Option<Vec<u8>>,
    pub(crate) then: Then,
}

#[derive(Clone, Copy)]
pub(crate) enum Then {
    /// Forwards the connection to this address.
    To(SocketAddr),
    Close,
    /// Keeps the connection open and says nothing more, until the client closes it.
    Hold,
}

/// One request as the client wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) greeting: Vec<u8>,
    /// Version, command, reserved, address type.
    pub(crate) head: [u8; 4],
    /// The address, as text when its type is "domain name".
    pub(crate) name: String,
    pub(crate) port: u16,
}

/// A running proxy; it stops when dropped, and its connections with it.
pub(crate) struct Proxy {
    pub(crate) addr: SocketAddr,
    state: Arc<Mutex<State>>,
    /// One permit for each reply to a request.
    replies: Arc<Semaphore>,
    task: JoinHandle<()>,
}

struct State {
    play: Play,
    /// What it plays from the request on to these names.
    named: HashMap<String, Play>,
    /// The connections accepted, also those that sent no request, those open now, and the most of them at one time.
    accepted: usize,
    open: usize,
    most: usize,
    requests: Vec<Request>,
}

/// An open connection of the count.
struct Counted(Arc<Mutex<State>>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.lock().unwrap().open -= 1;
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Proxy {
    /// A proxy that connects every request to `relay`.
    pub(crate) async fn to(relay: SocketAddr) -> Self {
        Self::play(Play {
            greeting: NO_AUTH.to_vec(),
            reply: Some(CONNECTED.to_vec()),
            then: Then::To(relay),
        })
        .await
    }

    pub(crate) async fn play(play: Play) -> Self {
        Self::on(TcpListener::bind("127.0.0.1:0").await.unwrap(), play)
    }

    pub(crate) fn on(listener: TcpListener, play: Play) -> Self {
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            play,
            named: HashMap::new(),
            accepted: 0,
            open: 0,
            most: 0,
            requests: Vec::new(),
        }));
        let replies = Arc::new(Semaphore::new(Semaphore::MAX_PERMITS));
        let (of, gate) = (Arc::clone(&state), Arc::clone(&replies));
        let task = tokio::spawn(async move {
            // The connections end with this task.
            let mut open = tokio::task::JoinSet::new();
            while let Ok((client, _)) = listener.accept().await {
                let mut now = of.lock().unwrap();
                now.accepted += 1;
                now.open += 1;
                now.most = now.most.max(now.open);
                let counted = Counted(Arc::clone(&of));
                open.spawn(serve(client, now.play.clone(), counted, Arc::clone(&gate)));
            }
        });
        Proxy {
            addr,
            state,
            replies,
            task,
        }
    }

    /// Plays `play` to every later connection.
    #[allow(dead_code, reason = "not every binary has a proxy that changes")]
    pub(crate) fn switch(&self, play: Play) {
        self.state.lock().unwrap().play = play;
    }

    /// Plays `play` from the request on to every later connection to `name`.
    #[allow(dead_code, reason = "not every binary has a proxy that changes")]
    pub(crate) fn name(&self, name: &str, play: Play) {
        let mut state = self.state.lock().unwrap();
        state.named.insert(name.to_owned(), play);
    }

    /// No request gets a reply from now on, but as many as `reply` lets go.
    #[allow(dead_code, reason = "not every binary holds the replies")]
    pub(crate) fn hold(&self) {
        self.replies.forget_permits(usize::MAX);
    }

    #[allow(dead_code, reason = "not every binary holds the replies")]
    pub(crate) fn reply(&self, requests: usize) {
        self.replies.add_permits(requests);
    }

    /// The connections open now, and the most at one time.
    #[allow(dead_code, reason = "not every binary counts them")]
    pub(crate) fn open(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap();
        (state.open, state.most)
    }

    pub(crate) fn url(&self) -> String {
        format!("socks5h://{}", self.addr)
    }

    pub(crate) fn accepted(&self) -> usize {
        self.state.lock().unwrap().accepted
    }

    pub(crate) fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }
}

/// One connection. An error ends it: the client sees the end of its socket.
async fn serve(
    mut client: TcpStream,
    mut play: Play,
    counted: Counted,
    replies: Arc<Semaphore>,
) -> std::io::Result<()> {
    // No Nagle delay: a delayed segment waits on a kernel timer that a paused clock does not see.
    client.set_nodelay(true)?;
    let mut greeting = vec![0; 2];
    client.read_exact(&mut greeting).await?;
    let mut methods = vec![0; usize::from(greeting[1])];
    client.read_exact(&mut methods).await?;
    greeting.extend(methods);
    client.write_all(&play.greeting).await?;
    if play.reply.is_some() {
        let mut head = [0; 4];
        client.read_exact(&mut head).await?;
        let len = match head[3] {
            1 => 4,
            3 => usize::from(client.read_u8().await?),
            _ => 16,
        };
        let mut name = vec![0; len];
        client.read_exact(&mut name).await?;
        let port = client.read_u16().await?;
        let name = String::from_utf8_lossy(&name).into_owned();
        {
            let mut state = counted.0.lock().unwrap();
            if let Some(named) = state.named.get(&name) {
                play = named.clone();
            }
            state.requests.push(Request {
                greeting,
                head,
                name,
                port,
            });
        }
        if let Some(reply) = &play.reply {
            // Never closed.
            replies.acquire().await.unwrap().forget();
            client.write_all(reply).await?;
        }
    }
    match play.then {
        Then::Close => {}
        Then::Hold => {
            let _ = tokio::io::copy(&mut client, &mut tokio::io::sink()).await;
        }
        Then::To(relay) => {
            let mut relay = TcpStream::connect(relay).await?;
            relay.set_nodelay(true)?;
            let _ = tokio::io::copy_bidirectional(&mut client, &mut relay).await;
        }
    }
    Ok(())
}
