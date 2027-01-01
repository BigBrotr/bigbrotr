//! All kinds of events, and one.

use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_pages::{kind, kinds};

use super::{By, Section, Served, chosen, limit};
use crate::http::Problem;
use crate::http::params::{self, Params};

pub(crate) struct Kinds;
pub(crate) struct Kind;

impl Served for Kinds {
    const PATH: &'static str = "/kinds";
    const NAME: &'static str = "kinds";
    const SAYS: &'static str =
        "The kinds of events: how many there are of each, by month, and on how many relays";
    const EXAMPLE: &'static str = include_str!("../../tests/data/kinds.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &kinds::CHOICES;
    const SECTIONS: &'static [Section] = kinds::SECTIONS;
    type Asked = (Asked, u16);
    type Answer = kinds::Kinds;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        let asked = chosen(Self::CHOICES, &["after"], p);
        Ok((asked, limit(p)))
    }

    async fn answer(by: By<'_>, (asked, limit): &Self::Asked) -> Result<kinds::Kinds, Problem> {
        let answer = by.query().all_kinds(asked.clone(), *limit, by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &kinds::Kinds, _: &Self::Asked) -> Page {
        kinds::page(answer)
    }
}

impl Served for Kind {
    const PATH: &'static str = "/kind/{kind}";
    const NAME: &'static str = "kind";
    const SAYS: &'static str = "One kind: how many events it has, by month, and on which relays";
    const EXAMPLE: &'static str = include_str!("../../tests/data/kind.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[("kind", "The number of the kind.")];
    const CHOICES: &'static [Choice] = &kind::CHOICES;
    const SECTIONS: &'static [Section] = kind::SECTIONS;
    type Asked = (u16, Asked);
    type Answer = kind::Kind;

    fn asked(names: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        let asked = chosen(Self::CHOICES, &[], p);
        let number = names.first().map_or("", String::as_str);
        Ok((params::part("kind", number, params::number)?, asked))
    }

    async fn answer(by: By<'_>, (number, asked): &Self::Asked) -> Result<kind::Kind, Problem> {
        let answer = by.query().one_kind(*number, asked.clone(), by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &kind::Kind, _: &Self::Asked) -> Page {
        kind::page(answer)
    }
}
