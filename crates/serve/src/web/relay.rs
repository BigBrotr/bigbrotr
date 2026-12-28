//! A relay as every page writes it. The URL comes from strangers: its parts are escaped text, and the link is written
//! by `http::link`.

use askama::Template;
use bigbrotr_core::url::{RelayUrl, canonical};

use super::fmt;
use super::head::Context;
use super::html::Html;

/// `wss://relay.example.org/inbox` as the link to the page of the relay, in the pages of `context`. It is text where
/// they have no page of a relay, and for a URL whose secret path a document hides (`wss://relay.example.org/…`): no page
/// has that address.
pub(super) fn link(context: &Context, url: &str) -> Html {
    written(url, whole(url).and_then(|relay| path(context, &relay)))
}

/// The page of the relay of `url`; `None` where the pages of `context` have none.
pub(super) fn path(context: &Context, url: &RelayUrl) -> Option<String> {
    let is_there = context.leads("/relays/{relay}");
    is_there.then(|| crate::http::link("/relays", url, None))
}

/// The relay of a URL that a document writes whole: a link can name it.
pub(super) fn whole(url: &str) -> Option<RelayUrl> {
    canonical(url).ok().filter(|relay| relay.as_str() == url)
}

/// The same words with no link: a relay that this installation has no page of.
pub(super) fn name(url: &str) -> Html {
    written(url, None)
}

/// The same words with a link to another page than that of the relay; none for a URL that hides a secret path.
pub(super) fn to(url: &str, href: impl FnOnce() -> String) -> Html {
    written(url, whole(url).map(|_| href()))
}

fn written(url: &str, href: Option<String>) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(href) = href %}<a class="url" href="{{ href }}">{% else %}<span class="url">{% endif %}<span>{{ scheme }}</span><span class="h{% if is_long %} any{% endif %}">{{ rest }}</span>{% if href.is_some() %}</a>{% else %}</span>{% endif %}"#,
        ext = "html"
    )]
    struct Url<'a> {
        href: Option<String>,
        scheme: &'a str,
        rest: String,
        /// Longer than the narrowest column of a list, as the keys of Tor and I2P are: it breaks anywhere.
        is_long: bool,
    }
    let at = url.find("://").map_or(0, |at| at + 3);
    let (scheme, rest) = url.split_at(at);
    Html::of(&Url {
        href,
        scheme,
        is_long: rest.len() > 36,
        rest: fmt::visible(rest),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Mounted;
    use crate::web::Reader;

    // Property: a canonical URL links to the page of its relay, and a URL with a hidden path is no link. Source of truth:
    // docs/spec/api.md#relay-path, and #access for the `/…` form.
    #[test]
    fn a_hidden_path_is_no_link() {
        let mut context = Context::default();
        let text = link(&context, "wss://relay.example.org/inbox");
        assert_eq!(text, name("wss://relay.example.org/inbox"));
        context.reader = Reader::Visitor;
        context.mounted = Mounted::of(&["/relays/{relay}"]);
        let relay = link(&context, "wss://relay.example.org/inbox");
        assert_eq!(
            relay.as_str(),
            r#"<a class="url" href="/relays/wss/relay.example.org/inbox"><span>wss://</span><span class="h">relay.example.org/inbox</span></a>"#
        );
        let hidden = link(&context, "wss://relay.example.org/…");
        assert_eq!(
            hidden.as_str(),
            r#"<span class="url"><span>wss://</span><span class="h">relay.example.org/…</span></span>"#
        );
    }
}
