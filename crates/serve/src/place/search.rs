//! The one box: it takes any words, and goes to the one thing that they name.

use bigbrotr_pages::page::Page;
use bigbrotr_pages::search;
use bigbrotr_pages::to::To;

use super::{By, Section, Served};
use crate::http::Problem;
use crate::http::params::Params;

/// The most characters of a question.
const LONGEST: usize = 1_024;

pub(crate) struct Search;

impl Served for Search {
    const PATH: &'static str = "/search";
    const NAME: &'static str = "search.place";
    const SAYS: &'static str = "What some words name: an event, a pubkey, a relay, a kind, a tag, or the names that have them";
    const EXAMPLE: &'static str = include_str!("../../tests/data/search.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const WORDS: &'static [&'static str] = &["q"];
    const SECTIONS: &'static [Section] = search::SECTIONS;
    type Asked = String;
    type Answer = search::Search;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<String, Problem> {
        let words = p.one("q", |words| match words.chars().count() {
            0..=LONGEST => Ok(words.to_owned()),
            _ => Err(format!("longer than {LONGEST} characters")),
        });
        Ok(words.unwrap_or_default())
    }

    async fn answer(by: By<'_>, words: &String) -> Result<search::Search, Problem> {
        Ok(by.query().search(words, by.budget()).await?)
    }

    fn goes(answer: &search::Search) -> Option<String> {
        answer.opens.as_ref().map(To::address)
    }

    fn page(answer: &search::Search, _: &String) -> Page {
        search::page(answer)
    }
}
