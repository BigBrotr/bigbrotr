//! The files that every page loads (docs/spec/web.md#speed), embedded in the binary by `bigbrotr-pages`.

use std::collections::HashMap;
use std::sync::LazyLock;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::Path;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_pages::style::FILES;

use crate::http::Problem;
use crate::http::pack::Kept;

/// The first segments of the path of every file: the version, and the hash of the files, because two builds of one
/// version can differ and a browser keeps a file for a year.
pub(super) static BASE: LazyLock<String> = LazyLock::new(|| {
    let mut hash = blake3::Hasher::new();
    for (_, _, bytes) in FILES {
        hash.update(bytes);
    }
    let hash = hash.finalize().to_hex();
    let hash = hash.get(..8).unwrap_or_default();
    format!("/static/{}-{hash}", env!("CARGO_PKG_VERSION"))
});

/// The files of text, packed at the first request for a file.
static PACKED: LazyLock<HashMap<&str, Kept>> = LazyLock::new(|| {
    let packed = FILES.iter();
    let packed = packed.filter_map(|(name, media, bytes)| Some((*name, Kept::of(media, bytes)?)));
    packed.collect()
});

/// Whether the raw `path` is the one of a file of this build.
pub(super) fn serves(path: &str) -> bool {
    let name = path
        .strip_prefix(BASE.as_str())
        .and_then(|rest| rest.strip_prefix('/'));
    name.is_some_and(|name| FILES.iter().any(|(file, _, _)| *file == name))
}

/// `/static/{build}/{*file}`.
pub(super) async fn file(Path((build, name)): Path<(String, String)>) -> Response {
    let file = FILES.iter().find(|(file, _, _)| *file == name);
    let (Some((name, media, bytes)), true) = (file, BASE.strip_prefix("/static/") == Some(&build))
    else {
        return Problem::no_route("this build has no such file").into_response();
    };
    (
        PACKED.get(name).cloned().map(Extension),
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
