//! The TLS front of the tests: a loopback `TlsAcceptor` with a certificate for `relay.test` that forwards each
//! connection to a replay relay, which has no TLS of its own. Only a guard with `roots()` trusts `LEAF`
//! (tests/data/tls/README.md).

// Test code: clippy.toml allows these in #[test] functions only.
#![allow(clippy::expect_used)]

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{RootCertStore, ServerConfig};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

/// The test CA.
const CA: &[u8] = include_bytes!("../data/tls/ca.der");
/// The leaf for `relay.test` that the test CA signed, valid to 9999.
pub(crate) const LEAF: &[u8] = include_bytes!("../data/tls/leaf.der");
/// The same leaf, expired on 2000-01-02.
pub(crate) const EXPIRED: &[u8] = include_bytes!("../data/tls/expired.der");
/// A leaf for `relay.test` signed by its own key.
pub(crate) const SELF_SIGNED: &[u8] = include_bytes!("../data/tls/self-signed.der");
/// The key of the three leaves.
const LEAF_KEY: &[u8] = include_bytes!("../data/tls/leaf.key.der");

/// The roots of a guard that trusts the front: the test CA alone.
pub(crate) fn roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(CA))
        .expect("the test CA parses as a trust anchor");
    roots
}

/// A running front; it stops when dropped.
pub(crate) struct Front {
    pub(crate) addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Front {
    /// Listens on 127.0.0.1 with `cert` (`LEAF`, `EXPIRED` or `SELF_SIGNED`) and forwards the plain bytes of each
    /// TLS connection to `relay`.
    pub(crate) async fn spawn(cert: &'static [u8], relay: SocketAddr) -> io::Result<Self> {
        // The provider of the dial, ring (docs/spec/code.md#admission).
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(LEAF_KEY)),
            )
            .map_err(io::Error::other)?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // No Nagle delay, as the replay relay: a delayed segment waits on a kernel timer of the wall
                    // clock, which a paused clock does not see, so the open timeout would fire with the bytes held.
                    let _ = client.set_nodelay(true);
                    // A refused handshake ends the connection: the dial reads the alert.
                    let Ok(mut tls) = acceptor.accept(client).await else {
                        return;
                    };
                    let Ok(mut upstream) = TcpStream::connect(relay).await else {
                        return;
                    };
                    let _ = upstream.set_nodelay(true);
                    let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
                });
            }
        });
        Ok(Front { addr, task })
    }
}
