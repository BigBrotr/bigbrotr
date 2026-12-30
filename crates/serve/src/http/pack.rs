//! The coding of a body (docs/spec/api.md#conventions, "Headers"): which one a client takes, and the bytes in it.

use std::io::Write;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, header};
use flate2::Compression;
use flate2::write::GzEncoder;

/// The smallest body that is packed.
const MIN_PACKED: usize = 1024;

/// A coding of an answer, the best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Coding {
    Zstd,
    /// What every client reads, for one that has no `zstd`.
    Gzip,
}

/// How much time a body is worth.
#[derive(Clone, Copy)]
pub(crate) enum Effort {
    /// Packed for one answer.
    Once,
    /// Packed one time for every answer.
    Kept,
}

impl Coding {
    pub(crate) const ALL: [Self; 2] = [Self::Zstd, Self::Gzip];

    fn name(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Gzip => "gzip",
        }
    }

    /// The `content-encoding` of a body in this coding.
    pub(crate) fn header(self) -> HeaderValue {
        HeaderValue::from_static(self.name())
    }

    /// The best one that `accept-encoding` names with a weight that is not 0 (RFC 9110, 12.5.3).
    pub(crate) fn asked(headers: &HeaderMap) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|coding| takes(headers, coding.name()))
    }

    /// `body` in this coding, or `None` for a fault of the encoder: the plain body is as right.
    pub(crate) fn pack(self, body: &[u8], effort: Effort) -> Option<Bytes> {
        let packed = match self {
            Self::Zstd => {
                let level = match effort {
                    Effort::Once => zstd::DEFAULT_COMPRESSION_LEVEL,
                    Effort::Kept => 19,
                };
                zstd::bulk::compress(body, level)
            }
            Self::Gzip => {
                let level = match effort {
                    Effort::Once => Compression::default(),
                    Effort::Kept => Compression::best(),
                };
                let mut encoder = GzEncoder::new(Vec::new(), level);
                encoder.write_all(body).and_then(|()| encoder.finish())
            }
        };
        packed.ok().map(Bytes::from)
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
pub(crate) fn pays(media: &str, body: &[u8]) -> bool {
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
