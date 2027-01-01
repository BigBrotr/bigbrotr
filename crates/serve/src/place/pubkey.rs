//! One pubkey, and all pubkeys.

use bigbrotr_core::PubKey;
use bigbrotr_core::nip19::{AUTHOR_FORMS, Input, decode};
use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_pages::{pubkey, pubkeys};
use bigbrotr_query::PubkeyAsked;
use serde_json::Value;

use super::{By, Section, Served, after, chosen, limit};
use crate::http::Problem;
use crate::http::params::{self, Params};

pub(crate) struct Pubkey;
pub(crate) struct Pubkeys;

/// A pubkey as people write it: hex, an npub or an nprofile.
pub(super) fn named(text: &str) -> Result<PubKey, String> {
    match decode(text) {
        Ok(Input::Author(key)) => Ok(key),
        // 64 hex characters can be both, and the address says which
        Ok(Input::Hex(id)) => Ok(PubKey(id.0)),
        Ok(Input::Event(_) | Input::Address(_)) => Err("an event, not a pubkey".to_owned()),
        Err(bad) => Err(bad.words(text, AUTHOR_FORMS)),
    }
}

impl Served for Pubkey {
    const PATH: &'static str = "/pubkey/{key}";
    const NAME: &'static str = "pubkey.place";
    const SAYS: &'static str =
        "One pubkey: what it says of itself, what it signed and which relays have it";
    const EXAMPLE: &'static str = include_str!("../../tests/data/pubkey.json");
    const NAMES: &'static [(&'static str, &'static str)] =
        &[("key", "The pubkey in hex, an npub or an nprofile.")];
    const SECTIONS: &'static [Section] = pubkey::SECTIONS;
    const CHOICES: &'static [Choice] = &pubkey::CHOICES;
    type Asked = (PubKey, PubkeyAsked);
    type Answer = pubkey::Pubkey;

    fn asked(names: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        // a form sends its field also when nobody wrote in it
        let other = p.one("seen_from", |text| match text {
            "" => Ok(None),
            text => named(text).map(Some),
        });
        let asked = PubkeyAsked {
            after: after(p),
            limit: limit(p),
            seen_from: other.flatten(),
        };
        let key = names.first().map_or("", String::as_str);
        Ok((params::part("key", key, named)?, asked))
    }

    async fn answer(by: By<'_>, (key, asked): &Self::Asked) -> Result<pubkey::Pubkey, Problem> {
        let (query, budget) = (by.query(), by.budget());
        // one after the other: a request has one statement at a time
        let seen_from = match asked.seen_from {
            Some(from) => Some(by.app.rank_from.seen(query, from, *key, budget).await?),
            None => None,
        };
        let mut answer = query.pubkey(key, asked, budget).await?;
        if let Some(rank) = &mut answer.rank {
            rank.seen_from = seen_from;
        }
        Ok(answer)
    }

    fn page(answer: &pubkey::Pubkey, _: &Self::Asked) -> Page {
        pubkey::page(answer)
    }

    fn signed(answer: &pubkey::Pubkey) -> Option<Value> {
        serde_json::to_value(&answer.signed.as_ref()?.event).ok()
    }
}

impl Served for Pubkeys {
    const PATH: &'static str = "/pubkeys";
    const NAME: &'static str = "pubkeys.place";
    const SAYS: &'static str =
        "The pubkeys of the ranking, each on one line, by the filters and the order";
    const EXAMPLE: &'static str = include_str!("../../tests/data/pubkeys.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &pubkeys::CHOICES;
    const SECTIONS: &'static [Section] = pubkeys::SECTIONS;
    type Asked = (Asked, u16);
    type Answer = pubkeys::Pubkeys;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        Ok((chosen(Self::CHOICES, &["after"], p), limit(p)))
    }

    async fn answer(by: By<'_>, (asked, limit): &Self::Asked) -> Result<pubkeys::Pubkeys, Problem> {
        let answer = by.query().pubkeys(asked.clone(), *limit, by.budget());
        Ok(answer.await?)
    }

    fn page(answer: &pubkeys::Pubkeys, _: &Self::Asked) -> Page {
        pubkeys::page(answer)
    }
}
