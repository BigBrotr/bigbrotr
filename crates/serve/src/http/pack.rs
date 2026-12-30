//! The coding of a body (docs/spec/api.md#conventions, "Headers"): which one a client takes, and the bytes in it.

use std::io::Write;

use axum::body::Bytes;
use axum::http::{HeaderMap, header};
use flate2::Compression;
use flate2::write::GzEncoder;

/// The smallest body that is packed.
const MIN_PACKED: usize = 1024;

/// The levels of `zstd` and `gzip`.
type Levels = (i32, u32);
/// For one answer. A stranger can write the text that takes the longest: 1 MiB of two letters is 17 ms of a thread of
/// serve, and 83 ms at the usual level 6 of `gzip`, which makes a page 4% smaller.
const AT_ONCE: Levels = (3, 3);
/// For every answer.
const KEPT: Levels = (19, 9);

/// A coding of an answer, the best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Coding {
    Zstd,
    /// What every client reads, for one that has no `zstd`.
    Gzip,
}

impl Coding {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Gzip => "gzip",
        }
    }

    /// The best one that `accept-encoding` names with a weight that is not 0 (RFC 9110, 12.5.3).
    pub(super) fn asked(headers: &HeaderMap) -> Option<Self> {
        [Self::Zstd, Self::Gzip]
            .into_iter()
            .find(|coding| takes(headers, coding.name()))
    }

    /// `body` in this coding, or `None` where the plain one goes out: it does not get smaller, or the encoder failed.
    /// `kept`: the same body, packed before.
    pub(super) fn pack(self, media: &str, body: &[u8], kept: Option<&Kept>) -> Option<Bytes> {
        match (kept, self) {
            (Some(kept), Self::Zstd) => kept.zstd.clone(),
            (Some(kept), Self::Gzip) => kept.gzip.clone(),
            (None, _) => pays(media, body)
                .then(|| self.packed(body, AT_ONCE))
                .flatten(),
        }
    }

    fn packed(self, body: &[u8], (zstd, gzip): Levels) -> Option<Bytes> {
        let packed = match self {
            Self::Zstd => zstd::bulk::compress(body, zstd),
            Self::Gzip => {
                let mut encoder = GzEncoder::new(Vec::new(), Compression::new(gzip));
                encoder.write_all(body).and_then(|()| encoder.finish())
            }
        };
        packed.ok().map(Bytes::from)
    }
}

/// On an answer whose body never changes in a build: the body in each coding.
#[derive(Clone)]
pub(crate) struct Kept {
    zstd: Option<Bytes>,
    gzip: Option<Bytes>,
}

impl Kept {
    /// `None`: a body that does not get smaller.
    pub(crate) fn of(media: &str, body: &[u8]) -> Option<Self> {
        pays(media, body).then(|| Self {
            zstd: Coding::Zstd.packed(body, KEPT),
            gzip: Coding::Gzip.packed(body, KEPT),
        })
    }
}

fn takes(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|coding| {
            let mut parts = coding.split(';').map(str::trim);
            let is_named = parts.next().is_some_and(|c| c.eq_ignore_ascii_case(name));
            let weight = parts.find_map(|p| p.strip_prefix("q=").or_else(|| p.strip_prefix("Q=")));
            is_named && weight.is_none_or(|q| q.parse::<f32>().is_ok_and(|q| q > 0.0))
        })
}

/// Whether a body of this media type gets smaller: a text of some size. The fonts and the images are packed already.
fn pays(media: &str, body: &[u8]) -> bool {
    let is_text = [
        "text/",
        "application/json",
        "application/problem+json",
        "image/svg+xml",
    ]
    .iter()
    .any(|text| media.starts_with(text));
    is_text && body.len() >= MIN_PACKED
}
