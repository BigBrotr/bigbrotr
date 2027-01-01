//! The handshake of the `ssl` check: one TLS handshake with the host and port of a relay, over a connection of the dial
//! guard, that gives the certificate and what its verification found.
//!
//! The handshake goes on when the certificate does not verify, so its protocol version is known. Nothing is sent over
//! it: the connection ends inside `handshake`, and no caller gets it. The signature of the handshake is checked in
//! each case: a certificate that the server cannot prove to own is no certificate of that server.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};

use bigbrotr_core::url::RelayUrl;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::MaybeTlsStream;

use crate::addr::{Kind, Table};
use crate::dial::{self, DialError, Failed, Guard, OPEN_TIMEOUT, Phases, Resolve};
use crate::stream::Stream;

/// What the verification of a certificate against the roots of the guard found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chain {
    Ok,
    Expired,
    NotYetValid,
    /// The certificate is not for the name of the host.
    Hostname,
    /// No root of the guard signs the chain that the server sent.
    UnknownIssuer,
    Revoked,
    /// Any other fault of the certificate.
    Bad,
}

impl Chain {
    fn of(verified: Result<(), rustls::Error>) -> Chain {
        let Err(rustls::Error::InvalidCertificate(e)) = verified else {
            return if verified.is_ok() {
                Chain::Ok
            } else {
                Chain::Bad
            };
        };
        match e {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => Chain::Expired,
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                Chain::NotYetValid
            }
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                Chain::Hostname
            }
            CertificateError::UnknownIssuer => Chain::UnknownIssuer,
            CertificateError::Revoked => Chain::Revoked,
            _ => Chain::Bad,
        }
    }
}

/// The certificate that a server sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presented {
    /// The certificate of the server, DER.
    pub leaf: Vec<u8>,
    /// How many certificates came with it.
    pub others: usize,
    pub chain: Chain,
}

/// What the handshake of the check gave, once TCP was connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handshake {
    pub peer: Option<SocketAddr>,
    /// The time of the handshake alone.
    pub ms: u32,
    /// `None`: the handshake ended before the server sent one.
    pub presented: Option<Presented>,
    /// `TLSv1.2` or `TLSv1.3`; the reason when the handshake did not end, which is no fault of the certificate.
    pub version: Result<&'static str, DialError>,
}

/// The handshake with the host and port of `url`, a clearnet `wss` relay, within `OPEN_TIMEOUT`. `Err`: no TCP
/// connection.
pub async fn handshake(
    url: &RelayUrl,
    guard: &Guard,
    resolver: &impl Resolve,
    table: &Table,
) -> Result<Handshake, Box<Failed>> {
    if !url.tls() {
        return Err(Failed::new(DialError::NotApplicable, Phases::default()));
    }
    let (tcp, wire) = dial::direct(url, guard, resolver, table, Kind::Other, OPEN_TIMEOUT).await?;
    let seen = Arc::new(Mutex::new(None));
    let shaken = async {
        let config = client(guard, Arc::clone(&seen))?;
        TlsConnector::from(Arc::new(config))
            .connect(dial::server_name(url)?, tcp)
            .await
            .map_err(|e| dial::io_reason(&e))
    };
    let version = match tokio::time::timeout_at(wire.deadline, shaken).await {
        // The client offers no other version.
        Ok(Ok(stream)) => version(stream.get_ref().1).ok_or(DialError::Protocol),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(DialError::Timeout),
    };
    let ms = dial::millis(Instant::now() - wire.connected);
    let presented = seen.lock().unwrap_or_else(PoisonError::into_inner).take();
    let peer = wire.peer;
    // Its place on the address goes back to the table once the connection has ended.
    drop(wire);
    Ok(Handshake {
        peer,
        ms,
        presented,
        version,
    })
}

fn version(tls: &rustls::ClientConnection) -> Option<&'static str> {
    match tls.protocol_version()? {
        rustls::ProtocolVersion::TLSv1_2 => Some("TLSv1.2"),
        rustls::ProtocolVersion::TLSv1_3 => Some("TLSv1.3"),
        _ => None,
    }
}

/// The certificate that `stream` was opened with, and the version of its TLS.
pub(crate) fn shown(stream: &MaybeTlsStream<Stream>) -> Option<(Vec<u8>, &'static str)> {
    let MaybeTlsStream::Rustls(stream) = stream else {
        return None;
    };
    let (_, tls) = stream.get_ref();
    let leaf = tls.peer_certificates()?.first()?;
    Some((leaf.to_vec(), version(tls)?))
}

/// The TLS client of one check: it puts what the server presents into `seen`.
fn client(guard: &Guard, seen: Arc<Mutex<Option<Presented>>>) -> Result<ClientConfig, DialError> {
    let provider = dial::provider();
    let verifier = WebPkiServerVerifier::builder_with_provider(
        Arc::clone(&guard.roots),
        Arc::clone(&provider),
    )
    .build()
    .map_err(|_| DialError::Tls("no root certificate"))?;
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| DialError::Tls(dial::tls_cause(&e)))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Witness { verifier, seen }))
        .with_no_client_auth())
}

/// A verifier that writes down the verdict of the real one and lets the handshake end. Only `handshake` makes one.
#[derive(Debug)]
struct Witness {
    verifier: Arc<WebPkiServerVerifier>,
    seen: Arc<Mutex<Option<Presented>>>,
}

impl ServerCertVerifier for Witness {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self.verifier.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(Presented {
            leaf: end_entity.to_vec(),
            others: intermediates.len(),
            chain: Chain::of(verified.map(|_| ())),
        });
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.verifier.supported_verify_schemes()
    }
}
