//! The places whose new page is still to come: each leads to the page of today that says the most of it. A line leaves
//! with the page that it names.

use axum::extract::Path;
use axum::http::Uri;
use axum::response::Redirect;
use axum::routing::get;
use bigbrotr_core::url::escape;

use crate::http::Pages;

/// The address of a place, and the page of today.
const TODAY: [(&str, &str); 7] = [
    ("/pubkeys", "/rank"),
    ("/kinds", "/"),
    ("/tags", "/"),
    ("/statistics", "/"),
    ("/installation", "/about"),
    ("/guide", "/about"),
    ("/data", "/docs"),
];

pub(super) fn pages(pages: Pages) -> Pages {
    let pages = TODAY.iter().fold(pages, |pages, (place, page)| {
        pages.public(place, get(async || Redirect::temporary(page)))
    });
    pages
        .public("/pubkey/{key}", get(pubkey))
        .public("/relay/{*url}", get(relay))
        .public("/kind/{number}", get(kind))
        .public("/tag/{name}", get(async || Redirect::temporary("/")))
        .public("/tag/{name}/{value}", get(tag))
        .public("/search", get(search))
}

async fn pubkey(Path(key): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/authors/{}", escape(&key)))
}

/// The rest of the address is the URL of the relay, as it is written.
async fn relay(uri: Uri) -> Redirect {
    let url = uri.path().strip_prefix("/relay/").unwrap_or_default();
    Redirect::temporary(&format!("/relays/{url}"))
}

async fn kind(Path(number): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/events?kinds={}", escape(&number)))
}

async fn tag(Path((name, value)): Path<(String, String)>) -> Redirect {
    let (name, value) = (escape(&name), escape(&value));
    Redirect::temporary(&format!("/events?%23{name}={value}"))
}

async fn search(uri: Uri) -> Redirect {
    Redirect::temporary(&format!("/go?{}", uri.query().unwrap_or_default()))
}
