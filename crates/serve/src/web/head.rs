//! What the frame of a page says besides the page: whose page it is and of when (docs/spec/web.md#context), and what
//! another site shows under its address (docs/spec/web.md#share).

use std::sync::Arc;

use askama::Template;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, header};
use bigbrotr_core::doc::{CallerLimits, CollectionScope, MissingWord, Verdict};
use bigbrotr_query::missing::{self, Part, Reason};
use bigbrotr_query::{Budget, Query};

use super::blocks::First;
use super::fmt::{self, To};
use super::html::Html;
use super::page::{Page, Place, Reader};
use super::state::{self, Lens};
use crate::http::{App, Caller, Client, Mounted, Problem};

/// Whose page it is, for whom, and under which origin: the same for every page of one request.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub reader: Reader,
    /// `[identity] name`.
    pub name: Option<String>,
    /// `https://observatory.example.org`, as the reader wrote it; `None` when the request names no host.
    pub origin: Option<String>,
    /// The hash of the configuration that this serve loaded, for the scope `ops`.
    pub config: Option<String>,
    /// For the scope `ops`; `None` also when PostgreSQL did not answer.
    pub verdict: Option<Verdict>,
    /// The pages of this serve.
    pub mounted: Mounted,
}

impl Context {
    /// The context of a request, without the verdict, which only a page reads.
    pub(crate) fn of(
        app: &App,
        mounted: Mounted,
        reader: Reader,
        client: Client,
        headers: &HeaderMap,
    ) -> Context {
        let ops = reader.is_ops();
        Context {
            reader,
            name: app.installation.name().map(str::to_owned),
            origin: origin(client.is_https, headers),
            config: ops.then(|| app.installation.config_hash().to_owned()),
            verdict: None,
            mounted,
        }
    }

    /// Why `part` has the `word` here (`missing::reason`).
    pub fn why(&self, word: MissingWord, part: Part, here: &CollectionScope) -> Reason {
        self.for_reader(missing::reason(word, part, here))
    }

    /// `why` for the reader of this page: a command is for an operator alone.
    pub fn for_reader(&self, why: Reason) -> Reason {
        Reason {
            fix: why.fix.filter(|_| self.reader.is_ops()),
            ..why
        }
    }

    /// Whether a link to the page at `path` leads somewhere: this serve has the page, and in `private` mode a reader
    /// with no token gets it.
    pub fn leads(&self, path: &str) -> bool {
        self.mounted.has(path) && (self.reader != Reader::Stranger || super::is_open(path))
    }

    /// The address of the page `path` with `rest` after it, a query; `None` where it leads nowhere.
    pub fn to(&self, path: &str, rest: &str) -> Option<String> {
        self.leads(path).then(|| format!("{path}{rest}"))
    }

    /// The page of the kind `kind`; `None` where the pages have none.
    pub fn kind(&self, kind: u16) -> Option<String> {
        let is_there = self.leads("/kinds/{kind}");
        is_there.then(|| format!("/kinds/{kind}"))
    }

    /// The number of a kind, which leads to its page.
    pub fn kind_link(&self, kind: u16) -> Html {
        #[derive(Template)]
        #[template(
            source = r#"{% if let Some(href) = href %}<a href="{{ href }}"><span class="d">{{ kind }}</span></a>{% else %}<span class="d">{{ kind }}</span>{% endif %}"#,
            ext = "html"
        )]
        struct OfKind {
            href: Option<String>,
            kind: u16,
        }
        let href = self.kind(kind);
        Html::of(&OfKind { href, kind })
    }

    /// `kinds 1, 30023`, each number a link, the first 20 of them: a key can sign events of every kind.
    pub fn kind_links(&self, kinds: &[u16]) -> Html {
        #[derive(Template)]
        #[template(
            source = r#"{% if kinds.len() == 1 %}kind{% else %}kinds{% endif %} {% for kind in kinds %}{% if !loop.first %}, {% endif %}{{ kind }}{% endfor %}{% if more > 0 %} and {{ fmt::number(more) }} more{% endif %}"#,
            ext = "html"
        )]
        struct Kinds {
            kinds: Vec<Html>,
            more: usize,
        }
        let First { rows, more } = First::of(kinds.iter(), 20, |_| 0);
        Html::of(&Kinds {
            kinds: rows.into_iter().map(|kind| self.kind_link(*kind)).collect(),
            more,
        })
    }

    /// `document`, a path of the API, where this serve answers it.
    pub fn json(&self, document: String) -> Option<String> {
        // a serve has the reference exactly when it has the API
        self.leads("/docs").then_some(document)
    }

    async fn with_verdict(mut self, app: &App) -> Context {
        if self.reader.is_ops() {
            self.verdict = app.installation.status().await.ok().map(|doc| doc.verdict);
        }
        self
    }

    /// The first 8 digits of the hash, the form in which a person compares two (docs/spec/config.md#reload).
    pub(super) fn config_shown(&self) -> Option<&str> {
        let hash = self.config.as_deref()?;
        Some(hash.get(..8).unwrap_or(hash))
    }

    pub(super) fn verdict_shown(&self) -> Html {
        self.verdict.as_ref().map_or_else(
            || state::lens(Lens::Unknown, "unknown"),
            |verdict| state::verdict(verdict.state),
        )
    }

    pub(super) fn reason(&self) -> Option<&str> {
        self.verdict.as_ref()?.reason.as_deref()
    }

    /// The words for this installation where another site names it.
    pub fn installation(&self) -> &str {
        self.name.as_deref().unwrap_or("a BigBrotr installation")
    }

    /// The line under the bar, on a page whose data are of `as_of_ms` (`Page`).
    pub(super) fn line(&self, as_of_ms: Option<i64>) -> Html {
        Html::of(&Line {
            context: self,
            version: env!("CARGO_PKG_VERSION"),
            data: match as_of_ms {
                None => Data::None,
                Some(..=0) => Data::NotYet,
                Some(ms) => Data::Of(fmt::instant(ms, To::Minute)),
            },
        })
    }
}

#[derive(Template)]
#[template(path = "context.html")]
struct Line<'a> {
    context: &'a Context,
    version: &'static str,
    data: Data,
}

/// What the line says of the time of the data.
enum Data {
    None,
    NotYet,
    Of(Html),
}

/// The front layer puts the context of the request into its extensions before any route.
impl FromRequestParts<Arc<App>> for Context {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Context, Problem> {
        let context = parts.extensions.get::<Context>().cloned();
        Ok(context.unwrap_or_default().with_verdict(app).await)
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

/// The request of a page: who asks, and the frame of the answer. A handler of a page takes it in place of a `Caller`.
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

    /// `Caller::both`.
    pub(super) fn both<A, B>(
        &self,
        first: impl Future<Output = A>,
        second: impl Future<Output = B>,
    ) -> impl Future<Output = (A, B)> {
        self.caller.both(first, second)
    }

    pub(super) fn limits(&self) -> CallerLimits {
        self.caller.limits()
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    /// The frame of the page `place`, with its name.
    pub fn at(&self, place: Place) -> Page {
        Page {
            place: Some(place),
            ..self.page(place.name()).going_on(place.go_on())
        }
    }

    /// The frame of a page with `title`, the thing first: `Author npub1…`.
    pub fn page(&self, title: impl Into<String>) -> Page {
        Page {
            title: title.into(),
            context: self.context.clone(),
            ..Page::default()
        }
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

/// What a public page gives to another site: its address without the parameters that only change the view, and one
/// sentence. Neither the sentence nor the title of the page holds a byte that a stranger wrote but ids, and the host
/// of a relay in the title of its page (docs/spec/web.md#share).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Share {
    /// `/events/<64 hex>`.
    pub path: String,
    pub description: String,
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
