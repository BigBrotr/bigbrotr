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

/// The whole URL, however long: the title of the page of the relay.
pub(super) fn title(url: &str) -> Html {
    let (scheme, rest) = parts(url);
    of_parts(url, None, scheme, fmt::visible(rest))
}

/// The same words with a link to another page than that of the relay; none for a URL that hides a secret path.
pub(super) fn to(url: &str, href: impl FnOnce() -> String) -> Html {
    written(url, whole(url).map(|_| href()))
}

fn parts(url: &str) -> (&str, &str) {
    url.split_at(url.find("://").map_or(0, |at| at + 3))
}

/// A long URL is cut (`fmt::stated`), and its title has it whole.
fn written(url: &str, href: Option<String>) -> Html {
    let (scheme, rest) = parts(url);
    of_parts(url, href, scheme, fmt::stated(rest))
}

fn of_parts(url: &str, href: Option<String>, scheme: &str, rest: String) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(href) = href %}<a class="url" href="{{ href }}"{% else %}<span class="url"{% endif %}{% if let Some(whole) = whole %} title="{{ whole }}"{% endif %}><span>{{ scheme }}</span><span class="h{% if is_long %} any{% endif %}">{% for part in parts %}{% if !loop.first %}<wbr>{% endif %}{{ part }}{% endfor %}</span>{% if href.is_some() %}</a>{% else %}</span>{% endif %}"#,
        ext = "html"
    )]
    struct Url<'a> {
        href: Option<String>,
        whole: Option<String>,
        scheme: &'a str,
        /// A line that is too narrow for the host breaks between its names, and inside one only when that is too long too.
        parts: Vec<&'a str>,
        /// Longer than the narrowest column of a list, as the keys of Tor and I2P are: it breaks anywhere.
        is_long: bool,
    }
    let whole = fmt::visible(url);
    Html::of(&Url {
        href,
        is_long: rest.len() > 36,
        whole: (whole.strip_prefix(scheme) != Some(&*rest)).then_some(whole),
        scheme,
        parts: rest.split_inclusive(['.', '/']).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Mounted;
    use crate::web::Reader;

    // Property: a long URL takes a bounded part of a line, wherever it stands but as the title of its own page, and its link and
    // its title have all of it; the key of an onion address is never cut. Source of truth: docs/spec/web.md#stated.
    #[test]
    fn a_long_url_is_cut() {
        let long = format!("wss://relay.example.org/{}", "inbox/".repeat(30));
        let shown = name(&long).to_string();
        let words = crate::web::html::read(&shown);
        assert!(words.contains('…') && words.chars().count() < 80, "{shown}");
        assert!(shown.contains(&format!("title=\"{long}\"")), "{shown}");
        assert_eq!(crate::web::html::read(title(&long).as_str()), long);
        let onion = format!("ws://{}.onion", "a".repeat(56));
        assert_eq!(crate::web::html::read(name(&onion).as_str()), onion);
        assert!(!name(&onion).to_string().contains("title="));
    }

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
            r#"<a class="url" href="/relays/wss/relay.example.org/inbox"><span>wss://</span><span class="h">relay.<wbr>example.<wbr>org/<wbr>inbox</span></a>"#
        );
        let hidden = link(&context, "wss://relay.example.org/…");
        assert_eq!(
            hidden.as_str(),
            r#"<span class="url"><span>wss://</span><span class="h">relay.<wbr>example.<wbr>org/<wbr>…</span></span>"#
        );
    }
}
