//! The files that every page loads (docs/spec/web.md#speed): the stylesheet, the fonts and the icon of the design
//! system, embedded from `design/study/system/`, so the binary serves the bytes that the design checks saw.

use std::collections::HashMap;
use std::sync::LazyLock;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_pages::style;

use super::html::Html;
use crate::http::Problem;
use crate::http::pack::Kept;

macro_rules! system {
    ($($name:literal: $media:literal),+ $(,)?) => {
        /// Name, media type, bytes.
        const FILES: &[(&str, &str, &[u8])] = &[$((
            $name,
            $media,
            include_bytes!(concat!("../../../../design/study/system/", $name)),
        )),+, (
            // What another site shows beside a link to a page (docs/spec/web.md#share).
            "social-card.png",
            "image/png",
            include_bytes!("../../../../design/brand/png/social-card.png"),
        )];
    };
}

system! {
    "bigbrotr.css": "text/css; charset=utf-8",
    "fonts/AtkinsonHyperlegibleNext-Italic.woff2": "font/woff2",
    "fonts/AtkinsonHyperlegibleNext.woff2": "font/woff2",
    "fonts/BigBrotrSigns.woff2": "font/woff2",
    "fonts/BigBrotrSignsMono.woff2": "font/woff2",
    "fonts/IosevkaFixed-Regular.woff2": "font/woff2",
    "fonts/IosevkaFixed-SemiBold.woff2": "font/woff2",
    "mark/favicon.svg": "image/svg+xml",
    "status.js": "text/javascript; charset=utf-8",
}

/// The sheet of the signs, without the element around it: each page holds the symbols once, and a sign is a `<use>` of
/// one of them.
pub(super) static SIGNS: LazyLock<Html> = LazyLock::new(|| {
    let sheet = include_str!("../../../../design/study/system/signs.svg");
    let symbols = sheet.find("<symbol").zip(sheet.rfind("</svg>"));
    Html::embedded(
        symbols
            .and_then(|(from, to)| sheet.get(from..to))
            .unwrap_or_default(),
    )
});

/// Every file with its path; those of `bigbrotr-pages` stand under `style/`.
static ALL: LazyLock<Vec<(String, &str, &[u8])>> = LazyLock::new(|| {
    let own = FILES
        .iter()
        .map(|(name, media, bytes)| ((*name).to_owned(), *media, *bytes));
    let style = style::FILES
        .iter()
        .map(|(name, media, bytes)| (format!("style/{name}"), *media, *bytes));
    own.chain(style).collect()
});

/// The first segments of the path of every file: the version, and the hash of the files, because two builds of one
/// version can differ and a browser keeps a file for a year.
pub(super) static BASE: LazyLock<String> = LazyLock::new(|| {
    let mut hash = blake3::Hasher::new();
    for (_, _, bytes) in ALL.iter() {
        hash.update(bytes);
    }
    let hash = hash.finalize().to_hex();
    let hash = hash.get(..8).unwrap_or_default();
    format!("/static/{}-{hash}", env!("CARGO_PKG_VERSION"))
});

/// The files of text, packed at the first request for a file.
static PACKED: LazyLock<HashMap<&str, Kept>> = LazyLock::new(|| {
    let packed = ALL
        .iter()
        .filter_map(|(name, media, bytes)| Some((name.as_str(), Kept::of(media, bytes)?)));
    packed.collect()
});

/// Whether the raw `path` is the one of a file of this build.
pub(super) fn serves(path: &str) -> bool {
    let name = path
        .strip_prefix(BASE.as_str())
        .and_then(|rest| rest.strip_prefix('/'));
    name.is_some_and(|name| ALL.iter().any(|(file, _, _)| *file == name))
}

/// `/static/{build}/{*file}`.
pub(super) async fn file(Path((build, name)): Path<(String, String)>) -> Response {
    let file = ALL.iter().find(|(file, _, _)| *file == name);
    let (Some((name, media, bytes)), true) = (file, BASE.strip_prefix("/static/") == Some(&build))
    else {
        return Problem::no_route("this build has no such file").into_response();
    };
    (
        PACKED.get(name.as_str()).cloned().map(Extension),
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(media)),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            ),
        ],
        Bytes::from_static(bytes),
    )
        .into_response()
}
