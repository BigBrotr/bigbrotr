//! A relay as every page writes it. The URL comes from strangers: its parts are escaped text, and the link is written
//! by `http::link`.

use askama::Template;
use bigbrotr_core::url::{RelayUrl, canonical};

use super::fmt;
use super::html::Html;

/// `wss://relay.example.org/inbox` as the link to the page of the relay. A URL whose secret path a document hides
/// (`wss://relay.example.org/…`) is text: no page has that address.
pub(super) fn link(url: &str) -> Html {
    written(
        url,
        whole(url).map(|relay| crate::http::link("/relays", &relay, None)),
    )
}

/// The relay of a URL that a document writes whole: a link can name it.
pub(super) fn whole(url: &str) -> Option<RelayUrl> {
    canonical(url).ok().filter(|relay| relay.as_str() == url)
}

/// The same words with no link: a relay that this installation has no page of.
pub(super) fn name(url: &str) -> Html {
    written(url, None)
}

fn written(url: &str, href: Option<String>) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(href) = href %}<a class="url" href="{{ href }}">{% else %}<span class="url">{% endif %}<span>{{ scheme }}</span><span class="h">{{ rest }}</span>{% if href.is_some() %}</a>{% else %}</span>{% endif %}"#,
        ext = "html"
    )]
    struct Url<'a> {
        href: Option<String>,
        scheme: &'a str,
        rest: String,
    }
    let at = url.find("://").map_or(0, |at| at + 3);
    let (scheme, rest) = url.split_at(at);
    Html::of(&Url {
        href,
        scheme,
        rest: fmt::visible(rest),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a canonical URL links to the page of its relay, and a URL with a hidden path is no link. Source of truth:
    // docs/spec/api.md#relay-path, and #access for the `/…` form.
    #[test]
    fn a_hidden_path_is_no_link() {
        let relay = link("wss://relay.example.org/inbox");
        assert_eq!(
            relay.as_str(),
            r#"<a class="url" href="/relays/wss/relay.example.org/inbox"><span>wss://</span><span class="h">relay.example.org/inbox</span></a>"#
        );
        let hidden = link("wss://relay.example.org/…");
        assert_eq!(
            hidden.as_str(),
            r#"<span class="url"><span>wss://</span><span class="h">relay.example.org/…</span></span>"#
        );
    }
}
