//! One relay, and all relays.

use bigbrotr_core::url::{RelayUrl, canonical, reference};
use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_pages::{relay, relays};
use bigbrotr_query::RelayAsked;

use super::guide::user_agent;
use super::{By, Served, after, limit};
use crate::http::Problem;
use crate::http::params::{self, Params};

pub(crate) struct Relay;
pub(crate) struct Relays;

/// A relay in an address: `tidewater.example`, its whole URL, or as the pages write it, `wss/tidewater.example/inbox`.
/// The router has undone the percent-encoding of `url::relay_path` already, so nothing is undone here.
pub(super) fn named(text: &str) -> Result<RelayUrl, String> {
    let url = match text.split_once('/') {
        Some((scheme @ ("ws" | "wss"), rest)) => canonical(&format!("{scheme}://{rest}")),
        _ => reference(text),
    };
    url.map_err(|e| format!("not a relay, as nos.lol or wss://nos.lol: {e}"))
}

impl Served for Relay {
    const PATH: &'static str = "/relay/{*url}";
    const NAME: &'static str = "relay.place";
    const SAYS: &'static str = "One relay: how it answers, what it says of itself, what it sent and how far back it was read";
    const EXAMPLE: &'static str = include_str!("../../tests/data/relay.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[(
        "url",
        "The relay: its host, or its URL as `wss/host/path`. Any address of a relay that has more than one.",
    )];
    type Asked = (RelayUrl, RelayAsked);
    type Answer = relay::Relay;

    fn asked(names: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        let asked = RelayAsked {
            after: after(p),
            limit: limit(p),
        };
        let url = names.first().map_or("", String::as_str);
        Ok((params::part("url", url, named)?, asked))
    }

    async fn answer(by: By<'_>, (url, asked): &Self::Asked) -> Result<relay::Relay, Problem> {
        let mut answer = by.query().one_relay(url, asked, by.budget()).await?;
        if let Some(how) = &mut answer.how_we_read {
            how.user_agent = user_agent(by);
            how.contact.clone_from(&by.app.installation.about.contact);
        }
        Ok(answer)
    }

    fn page(answer: &relay::Relay, _: &Self::Asked) -> Page {
        relay::page(answer)
    }
}

impl Served for Relays {
    const PATH: &'static str = "/relays";
    const NAME: &'static str = "relays";
    const SAYS: &'static str =
        "The relays, by what they answer, what they state and where they are";
    const EXAMPLE: &'static str = include_str!("../../tests/data/relays.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &relays::CHOICES;
    type Asked = (Asked, u16);
    type Answer = relays::Relays;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        Ok((chosen(Self::CHOICES, &["after"], p), limit(p)))
    }

    async fn answer(by: By<'_>, (asked, limit): &Self::Asked) -> Result<relays::Relays, Problem> {
        Ok(by
            .query()
            .all_relays(asked.clone(), *limit, by.budget())
            .await?)
    }

    fn page(answer: &relays::Relays, _: &Self::Asked) -> Page {
        relays::page(answer)
    }
}

/// What a reader chose of `choices`, and of `others` of the address. A form sends each of its fields, so an empty one is no choice.
pub(super) fn chosen(choices: &'static [Choice], others: &[&'static str], p: &mut Params) -> Asked {
    let names = choices.iter().map(|choice| choice.name);
    let names = names.chain(others.iter().copied());
    let value = |name: &'static str, p: &mut Params| {
        let value = p.one(name, |value| Ok(value.to_owned()));
        Some((name, value.filter(|value| !value.is_empty())?))
    };
    Asked(names.filter_map(|name| value(name, p)).collect())
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::url::relay_path;

    use super::*;

    #[test]
    fn a_relay_has_a_name_in_an_address() {
        for (text, url) in [
            ("nos.lol", "wss://nos.lol"),
            ("wss/nos.lol/inbox", "wss://nos.lol/inbox"),
            ("wss://nos.lol/inbox", "wss://nos.lol/inbox"),
            ("wss/wss.example", "wss://wss.example"),
            ("ws/10.example", "ws://10.example"),
            ("wss/nos.lol/a%20b", "wss://nos.lol/a%20b"),
            ("wss/nos.lol/a%2520b", "wss://nos.lol/a%2520b"),
            ("wss/nos.lol/-/b", "wss://nos.lol/-/b"),
        ] {
            assert_eq!(named(text).unwrap().as_str(), url, "{text}");
        }
        for text in ["", "nos", "https://nos.lol"] {
            assert!(named(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_address_that_a_page_writes_is_read_back() {
        for url in [
            "wss://nos.lol/a%20b",
            "wss://nos.lol/-/b",
            "wss://nos.lol/a%2520b",
        ] {
            let path = relay_path(url);
            // as the router does
            let once = path.replace("%2D", "-").replace("%25", "%");
            assert_eq!(named(&once).unwrap().as_str(), url, "{path}");
        }
    }
}
