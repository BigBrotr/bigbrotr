//! A byte meter between an actor and a relay, on real loopback sockets: a TCP proxy that logs each write of relay
//! bytes to the actor with its time on the tokio clock. It reads no frame and shares no code with the actor, so its
//! log is an independent count of the bytes the relay sent. The bytes that the actor has not read yet sit in the
//! kernel: the receive queue of the actor's socket and the send queue of the meter's, which `queued` reads from
//! `/proc/net/tcp`. Written minus queued is what the actor read.

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

/// One connection through the meter.
#[derive(Clone, Debug, Default)]
pub(crate) struct Conn {
    /// The port of the actor's socket, and of the meter's listener.
    pub(crate) actor_port: u16,
    pub(crate) meter_port: u16,
    /// The bytes of the HTTP answer to the upgrade: up to its empty line.
    pub(crate) http: u64,
    /// Each write to the actor: its end time and the bytes written so far.
    pub(crate) sent: Vec<(Instant, u64)>,
    /// What the actor had read at the last `read_all` that found the connection open: written minus queued.
    pub(crate) read: u64,
}

impl Conn {
    pub(crate) fn total(&self) -> u64 {
        self.sent.last().map_or(0, |(_, n)| *n)
    }
}

pub(crate) struct Meter {
    pub(crate) addr: SocketAddr,
    conns: Arc<Mutex<Vec<Conn>>>,
}

impl Meter {
    /// A meter in front of the relay at `relay`.
    pub(crate) async fn spawn(relay: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let conns = Arc::new(Mutex::new(Vec::new()));
        let shared = conns.clone();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, peer)) = listener.accept().await else {
                    return;
                };
                let i = {
                    let mut conns = shared.lock().unwrap();
                    conns.push(Conn {
                        actor_port: peer.port(),
                        meter_port: addr.port(),
                        ..Conn::default()
                    });
                    conns.len() - 1
                };
                tokio::spawn(forward(tcp, relay, i, shared.clone()));
            }
        });
        Self { addr, conns }
    }

    pub(crate) fn conns(&self) -> Vec<Conn> {
        self.conns.lock().unwrap().clone()
    }

    /// The bytes written to the actor on every connection.
    pub(crate) fn sent(&self) -> u64 {
        self.conns().iter().map(Conn::total).sum()
    }

    /// The bytes of the HTTP answers.
    pub(crate) fn http(&self) -> u64 {
        self.conns().iter().map(|c| c.http).sum()
    }

    /// The bytes written to the actor that it has not read: in the kernel queues of each connection now.
    pub(crate) fn queued(&self) -> u64 {
        let conns = self.conns();
        let table = queues(&conns);
        conns.iter().filter_map(|c| queued(&table, c)).sum()
    }

    /// What the actors read of each meter, summed, from one state of the kernel queues: written minus queued on each
    /// open connection. A closed connection keeps what it had read at the last call that found it open: its socket
    /// read nothing after, and the kernel dropped what it held.
    pub(crate) fn read_all(meters: &[&Meter]) -> u64 {
        let table = queues(&meters.iter().flat_map(|m| m.conns()).collect::<Vec<_>>());
        let mut read = 0;
        for m in meters {
            for c in m.conns.lock().unwrap().iter_mut() {
                if let Some(q) = queued(&table, c) {
                    c.read = c.total().checked_sub(q).unwrap_or_else(|| {
                        panic!(
                            "the kernel queues {q} B on a connection the meter wrote {} B to",
                            c.total()
                        )
                    });
                }
                read += c.read;
            }
        }
        read
    }
}

/// The send and receive queues of each IPv4 socket, by its local and remote port.
type Queues = HashMap<(u16, u16), (u64, u64)>;

/// The kernel table when the bytes of `conns` stand still: two reads in a row that show the same queues. One read
/// visits the two sockets of a connection one after the other, and bytes that the kernel moves from the meter's to the
/// actor's between the two visits are in neither, so they look read. Nothing reads or writes these sockets meanwhile:
/// the tasks of the test share this thread. So the kernel ends its moves, and equal receive queues mean that none
/// arrived between the two reads.
fn queues(conns: &[Conn]) -> Queues {
    let mut last = table();
    loop {
        let now = table();
        let still = |a, b| last.get(&(a, b)) == now.get(&(a, b));
        if conns
            .iter()
            .all(|c| still(c.actor_port, c.meter_port) && still(c.meter_port, c.actor_port))
        {
            return now;
        }
        last = now;
    }
}

/// The kernel table now, read and parsed once for every connection of a check: the host can hold thousands of sockets.
fn table() -> Queues {
    let port = |addr: &str| u16::from_str_radix(addr.rsplit(':').next().unwrap(), 16).unwrap();
    let bytes = |hex: &str| u64::from_str_radix(hex, 16).unwrap();
    let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
    let mut queues = Queues::new();
    for line in table.lines().skip(1) {
        let mut fields = line.split_whitespace().skip(1);
        let ports = (port(fields.next().unwrap()), port(fields.next().unwrap()));
        let (tx, rx) = fields.nth(1).unwrap().split_once(':').unwrap();
        queues.entry(ports).or_insert((bytes(tx), bytes(rx)));
    }
    queues
}

/// The bytes queued in the kernel on the connection `c`: the receive queue of the actor's socket and the send
/// queue of the meter's; `None` when both sockets are gone.
fn queued(table: &Queues, c: &Conn) -> Option<u64> {
    let actor = table.get(&(c.actor_port, c.meter_port));
    let meter = table.get(&(c.meter_port, c.actor_port));
    if actor.is_none() && meter.is_none() {
        return None;
    }
    Some(actor.map_or(0, |(_, rx)| *rx) + meter.map_or(0, |(tx, _)| *tx))
}

/// Copies both ways until either side ends; logs each write to the actor.
async fn forward(tcp: TcpStream, relay: SocketAddr, i: usize, conns: Arc<Mutex<Vec<Conn>>>) {
    // No Nagle delay: a delayed segment waits on a kernel timer of the wall clock, which the paused clock does not
    // see (`common::tap`).
    tcp.set_nodelay(true).unwrap();
    let upstream = TcpStream::connect(relay).await.unwrap();
    upstream.set_nodelay(true).unwrap();
    let (mut from_actor, mut to_actor) = tcp.into_split();
    let (mut from_relay, mut to_relay) = upstream.into_split();
    let up = async move {
        let _ = tokio::io::copy(&mut from_actor, &mut to_relay).await;
        let _ = to_relay.shutdown().await;
    };
    let down = async move {
        let mut buf = vec![0; 64 * 1024];
        let mut total = 0u64;
        // The bytes of the HTTP answer so far, until its end is found.
        let mut head: Option<Vec<u8>> = Some(Vec::new());
        loop {
            let n = match from_relay.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if let Some(bytes) = head.as_mut() {
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    conns.lock().unwrap()[i].http = u64::try_from(end + 4).unwrap();
                    head = None;
                }
            }
            // Each write counts when it returns: the kernel queues its bytes then, also those of a partial write.
            let mut rest = &buf[..n];
            while !rest.is_empty() {
                let w = match to_actor.write(rest).await {
                    Ok(0) | Err(_) => break,
                    Ok(w) => w,
                };
                total += u64::try_from(w).unwrap();
                conns.lock().unwrap()[i].sent.push((Instant::now(), total));
                rest = &rest[w..];
            }
            if !rest.is_empty() {
                break;
            }
        }
        let _ = to_actor.shutdown().await;
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}
