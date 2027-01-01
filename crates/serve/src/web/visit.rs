//! Who asks for a page, and under which address of this installation.

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, header};
use bigbrotr_query::{Budget, Query};

use crate::http::{App, Caller, Client, Mounted, Problem};

/// Who reads a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reader {
    /// No token in `private` mode: only the login.
    #[default]
    Stranger,
    /// No token in `public` mode.
    Visitor,
    /// A token, in `public` or in `private` mode; `ops`: its scope opens what is of the operator.
    Token { public: bool, ops: bool },
}

impl Reader {
    /// The installation runs in `public` mode.
    pub fn in_public(self) -> bool {
        matches!(self, Reader::Visitor | Reader::Token { public: true, .. })
    }
}

/// The same for every page of one request.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub reader: Reader,
    /// `https://observatory.example.org`, as the reader wrote it; `None` when the request names no host.
    pub origin: Option<String>,
    /// The pages of this serve.
    pub mounted: Mounted,
}

impl Context {
    pub(crate) fn of(
        mounted: Mounted,
        reader: Reader,
        client: Client,
        headers: &HeaderMap,
    ) -> Context {
        Context {
            reader,
            origin: origin(client.is_https, headers),
            mounted,
        }
    }

    /// Whether a link to the page at `path` leads somewhere: this serve has the page, and in `private` mode a reader
    /// with no token gets it.
    pub fn leads(&self, path: &str) -> bool {
        self.mounted.has(path) && (self.reader != Reader::Stranger || super::is_open(path))
    }
}

/// The front layer puts the context of the request into its extensions before any route.
impl<S: Sync> FromRequestParts<S> for Context {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Context, Problem> {
        Ok(parts
            .extensions
            .get::<Context>()
            .cloned()
            .unwrap_or_default())
    }
}

/// The scheme and the host of the request. The bytes of a host only: what else a client puts there would be an address of
/// its own choice in the page.
fn origin(is_https: bool, headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let of_a_host = |b: u8| b.is_ascii_alphanumeric() || b".-:[]".contains(&b);
    (!host.is_empty() && host.bytes().all(of_a_host)).then(|| {
        let scheme = if is_https { "https" } else { "http" };
        format!("{scheme}://{host}")
    })
}

/// The request of a page. Its handler takes it in place of a `Caller`.
pub struct Visit {
    caller: Caller,
    context: Context,
}

impl Visit {
    pub fn query(&self) -> &Query {
        self.caller.query()
    }

    pub fn budget(&self) -> Budget {
        self.caller.budget()
    }

    pub fn context(&self) -> &Context {
        &self.context
    }
}

impl FromRequestParts<Arc<App>> for Visit {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Visit, Problem> {
        Ok(Visit {
            caller: Caller::from_request_parts(parts, app).await?,
            context: Context::from_request_parts(parts, app).await?,
        })
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    // Property: the origin of a page is the host that the reader wrote with the scheme of the client, and a header that is
    // no host gives none, so no page names an address that a client made up from other bytes. Source of truth: RFC 3986,
    // 3.2.2 (the bytes of a registered name, of an IPv4 and of an IPv6 address) and docs/spec/web.md#share.
    #[test]
    fn an_origin_is_a_host() {
        let of = |host: &'static [u8]| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_bytes(host).unwrap());
            [false, true].map(|is_https| origin(is_https, &headers))
        };
        for host in ["observatory.example.org", "127.0.0.1:7070", "[::1]:7070"] {
            let origins = ["http", "https"].map(|scheme| Some(format!("{scheme}://{host}")));
            assert_eq!(of(host.as_bytes()), origins);
        }
        for host in [
            &b""[..],
            b"a b",
            b"a/b",
            b"a\"onload=x",
            b"a@b",
            b"a?b",
            b"\xff",
        ] {
            assert_eq!(of(host), [None, None], "{host:?}");
        }
        assert_eq!(origin(true, &HeaderMap::new()), None);
    }
}
