//! A TCP proxy to an engine that a test turns off (every connection cut, every new one closed) and on, or that closes
//! its next connections only, as an engine that is up again after them.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const OFF: usize = usize::MAX;

pub(crate) struct Proxy {
    pub(crate) addr: SocketAddr,
    /// How many of the next connections it closes: `OFF` is all of them.
    closes: Arc<AtomicUsize>,
    links: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Proxy {
    pub(crate) async fn to(target: String) -> Proxy {
        Self::on(Ipv4Addr::LOCALHOST, Arc::new(Mutex::new(target))).await
    }

    /// On a port of `ip`; each new connection goes to what `target` holds then, so the target can move.
    pub(crate) async fn on(ip: Ipv4Addr, target: Arc<Mutex<String>>) -> Proxy {
        let listener = TcpListener::bind((ip, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let closes = Arc::new(AtomicUsize::new(0));
        let links = Arc::new(Mutex::new(Vec::new()));
        let (left, all) = (Arc::clone(&closes), Arc::clone(&links));
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let next = |n: usize| {
                    if n == OFF {
                        Some(OFF)
                    } else {
                        n.checked_sub(1)
                    }
                };
                if left
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, next)
                    .is_ok()
                {
                    continue;
                }
                let target = target.lock().unwrap().clone();
                all.lock().unwrap().push(tokio::spawn(async move {
                    if let Ok(mut server) = TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                }));
            }
        });
        Proxy {
            addr,
            closes,
            links,
        }
    }

    /// Closes the next `n` new connections, then passes the others on.
    pub(crate) fn close_next(&self, n: usize) {
        self.closes.store(n, Ordering::SeqCst);
    }

    pub(crate) fn set(&self, up: bool) {
        self.close_next(if up { 0 } else { OFF });
        if !up {
            for link in self.links.lock().unwrap().drain(..) {
                link.abort();
            }
        }
    }
}
