//! What a crawler may read (docs/spec/web.md#crawlers): `/robots.txt`, `/sitemap.xml`, and the header that keeps a page
//! out of an index.

use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_pages::to::{Place, To};

use super::html::etag;
use super::visit::{Context, Reader, Visit};
use crate::http::Problem;

/// The paths that no index holds in `public` mode, each with what is below it.
const CLOSED: [&str; 6] = [
    "/event", "/events", "/pubkey", "/pubkeys", "/search", "/v1/",
];

/// The pages of the sitemap beside those of the relays.
const PAGES: [Place; 7] = [
    Place::Overview,
    Place::Relays,
    Place::Kinds,
    Place::Tags,
    Place::Statistics,
    Place::Installation,
    Place::Guide,
];

/// The most addresses of one sitemap (sitemaps.org).
const MAX_ADDRESSES: usize = 50_000;

/// The `x-robots-tag` of the answer to `reader` at the raw `path`.
pub(crate) fn tag(reader: Reader, path: &str) -> Option<HeaderValue> {
    if !reader.in_public() {
        return Some(HeaderValue::from_static("noindex, nofollow"));
    }
    let closed = CLOSED.iter().any(|closed| {
        path.strip_prefix(closed)
            .is_some_and(|rest| closed.ends_with('/') || rest.is_empty() || rest.starts_with('/'))
    });
    closed.then(|| HeaderValue::from_static("noindex"))
}

/// `GET /robots.txt`. It has no line for a page that is open: the longest rule wins (RFC 9309, 2.2.2), so `Allow:
/// /relays` would open each filter of the relay list against `/*?`.
pub(super) async fn robots(context: Context) -> Response {
    let mut rules = "User-agent: *\n".to_owned();
    if context.reader.in_public() {
        rules.push_str("Allow: /\n");
        for closed in CLOSED.iter().chain(&["/*?"]) {
            rules.push_str(&format!("Disallow: {closed}\n"));
        }
        if let Some(origin) = &context.origin {
            rules.push_str(&format!("Sitemap: {origin}/sitemap.xml\n"));
        }
    } else {
        rules.push_str("Disallow: /\n");
    }
    let text = HeaderValue::from_static("text/plain; charset=utf-8");
    let headers = [(header::CONTENT_TYPE, text), (header::ETAG, etag(&rules))];
    (headers, rules).into_response()
}

/// `GET /sitemap.xml`, of `public` mode alone: in `private` mode there is nothing for a crawler. A relay with a secret
/// path is not in it.
pub(super) async fn sitemap(visit: Visit) -> Result<Response, Problem> {
    let context = visit.context();
    let origin = context.origin.as_deref();
    let Some(origin) = origin.filter(|_| context.reader.in_public()) else {
        return Err(Problem::no_route("this installation has no sitemap"));
    };
    let relays = visit.query().collected_relays().await?;
    let relays = relays
        .iter()
        .map(|relay| Place::Relay(relay.as_str().to_owned()));
    let places = PAGES.into_iter().chain(relays).take(MAX_ADDRESSES);
    let mut map = r#"<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
"#
    .to_owned();
    for place in places {
        // `To` leaves one character of markup in an address, and the origin is a host
        let path = To::from(place).address().replace('&', "&amp;");
        map.push_str(&format!("<url><loc>{origin}{path}</loc></url>\n"));
    }
    map.push_str("</urlset>\n");
    let xml = HeaderValue::from_static("application/xml; charset=utf-8");
    let headers = [(header::CONTENT_TYPE, xml), (header::ETAG, etag(&map))];
    Ok((headers, map).into_response())
}
