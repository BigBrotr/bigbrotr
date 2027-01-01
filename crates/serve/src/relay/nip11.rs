//! The NIP-11 document: what a client learns before it asks, from the limits and the surfaces in force.

use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::AccessMode;
use bigbrotr_core::doc::DEFAULT_LIMIT;
use bigbrotr_core::filter::MAX_LIMIT;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_query::{Publication, Signer};
use serde::Serialize;
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::frame::{MAX_MESSAGE, MAX_SUB};
use crate::http::{App, Problem};

const TYPE: &str = "application/nostr+json";
const SOFTWARE: &str = "https://github.com/BigBrotr/bigbrotr";
/// What the document says for this long: it reads the engines, and everybody may ask for it.
const LIFE: Duration = Duration::from_secs(10);

#[derive(Serialize)]
struct Document<'a> {
    name: &'a str,
    description: &'static str,
    software: &'static str,
    version: &'a str,
    /// The operator: a key, or another way to reach them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contact: Option<&'a str>,
    /// The key that signs the own events.
    #[serde(rename = "self", skip_serializing_if = "Option::is_none")]
    signs: Option<String>,
    supported_nips: Vec<u16>,
    limitation: Limitation,
}

#[derive(Serialize)]
struct Limitation {
    max_message_length: usize,
    max_subscriptions: usize,
    max_subid_length: usize,
    max_limit: u16,
    default_limit: u16,
    auth_required: bool,
    restricted_writes: bool,
}

/// The document as it was last written.
#[derive(Default)]
pub(super) struct Kept(Mutex<Option<(Instant, Arc<str>)>>);

/// Whether a request asks for the document and not for a page.
pub(super) fn is_asked(headers: &HeaderMap) -> bool {
    let mut lines = headers.get_all(header::ACCEPT).iter();
    lines.any(|v| v.to_str().is_ok_and(|v| v.contains(TYPE)))
}

/// The three headers with which NIP-11 opens the document to the page of any origin.
pub(super) fn share(mut response: Response) -> Response {
    let headers = response.headers_mut();
    let open: [(HeaderName, &'static str); 3] = [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS"),
    ];
    for (name, value) in open {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

pub(super) async fn document(app: &App) -> Result<Response, Problem> {
    let mut kept = app.relay().document.0.lock().await;
    let text = match &*kept {
        Some((at, text)) if at.elapsed() < LIFE => Arc::clone(text),
        _ => {
            let text: Arc<str> = write(app).await?.into();
            *kept = Some((Instant::now(), Arc::clone(&text)));
            text
        }
    };
    Ok(([(header::CONTENT_TYPE, TYPE)], text.to_string()).into_response())
}

/// The key of the contact `nostr:npub1…`; `None` for another URI (docs/spec/config.md#identity).
fn key_of(contact: &str) -> Option<String> {
    match nip19::decode(contact.strip_prefix("nostr:")?) {
        Ok(Input::Author(key)) => Some(hex::encode(key.0)),
        _ => None,
    }
}

async fn signer(app: &App, publication: Publication) -> Result<Option<Signer>, Problem> {
    let signers = app.own_signers().await?;
    Ok(signers.into_iter().find(|s| s.publication == publication))
}

/// The NIPs that the relay of this serve has.
pub(crate) async fn nips(app: &App) -> Result<Vec<u16>, Problem> {
    let nips = [
        (1, true),
        (11, true),
        (42, true),
        (45, true),
        (50, app.has_search().await?),
        (66, signer(app, Publication::Nip66).await?.is_some()),
        (67, true),
        (77, true),
        (85, signer(app, Publication::Nip85).await?.is_some()),
    ];
    let nips = nips.into_iter();
    Ok(nips
        .filter_map(|(nip, is_served)| is_served.then_some(nip))
        .collect())
}

async fn write(app: &App) -> Result<String, Problem> {
    let has_search = app.has_search().await?;
    let about = &app.installation.about;
    let contact = about.contact.as_deref();
    let key = contact.and_then(key_of);
    let monitor = signer(app, Publication::Nip66).await?;
    let document = Document {
        name: app.installation.name().unwrap_or("a BigBrotr installation"),
        description: if has_search {
            "Read-only archive of a BigBrotr installation. Events are served unchanged and verifiable. search: newest \
             first."
        } else {
            "Read-only archive of a BigBrotr installation. Events are served unchanged and verifiable."
        },
        software: SOFTWARE,
        version: &about.software.version,
        contact: contact.filter(|_| key.is_none()),
        pubkey: key,
        signs: monitor.map(|signer| hex::encode(signer.pubkey)),
        supported_nips: nips(app).await?,
        limitation: Limitation {
            max_message_length: MAX_MESSAGE,
            max_subscriptions: app.relay().limits.subscriptions,
            max_subid_length: MAX_SUB,
            max_limit: MAX_LIMIT,
            default_limit: DEFAULT_LIMIT,
            auth_required: about.access_mode == AccessMode::Private,
            restricted_writes: true,
        },
    };
    serde_json::to_string(&document).map_err(|_| Problem::internal())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the contact that `[identity]` takes for a key is the `pubkey` of the document, and another URI is none.
    // Source of truth: docs/spec/api.md#archive-relay (the NIP-11 document) and the example of NIP-19.
    #[test]
    fn a_contact_that_is_a_key() {
        let npub = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
        let key = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";
        assert_eq!(key_of(&format!("nostr:{npub}")).as_deref(), Some(key));
        for other in ["mailto:ops@example.org", "https://example.org/contact"] {
            assert_eq!(key_of(other), None);
        }
    }
}
