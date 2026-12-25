//! The HTTP client of the connections that a person names or that the binary fixes: the alert targets, the releases at
//! GitHub, and the port of a role that `health` asks (docs/spec/security.md#outbound). No relay is ever reached through
//! it: `net::dial` does that.

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;

pub(crate) type HttpsClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

/// A client with the root certificates of the build. `Err` says why TLS does not start.
pub(crate) fn client() -> Result<HttpsClient, String> {
    // ring, never aws-lc-rs (docs/spec/code.md#admission), as the backup target of the store.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(provider)
        .map_err(|e| e.to_string())?
        .https_or_http()
        .enable_http1()
        .build();
    Ok(Client::builder(hyper_util::rt::TokioExecutor::new()).build(https))
}
