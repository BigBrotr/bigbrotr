//! The statistics: one number of each, and one with all that is known of it.

use bigbrotr_core::doc::ProblemField;
use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_pages::statistics;
use bigbrotr_query::invalid;

use super::{By, Section, Served, chosen};
use crate::http::Problem;
use crate::http::params::{self, Params};

pub(crate) struct Statistics;
pub(crate) struct Statistic;

impl Served for Statistics {
    const PATH: &'static str = "/statistics";
    const NAME: &'static str = "statistics";
    const SAYS: &'static str = "One number of each statistic, now and by month";
    const EXAMPLE: &'static str = include_str!("../../tests/data/statistics.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &statistics::CHOICES_OF_ALL;
    const SECTIONS: &'static [Section] = statistics::SECTIONS_OF_ALL;
    type Asked = Asked;
    type Answer = statistics::All;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Asked, Problem> {
        Ok(chosen(Self::CHOICES, &[], p))
    }

    async fn answer(by: By<'_>, asked: &Asked) -> Result<statistics::All, Problem> {
        let answer = by.query().statistics(asked.clone(), by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &statistics::All, _: &Asked) -> Page {
        statistics::all(answer)
    }
}

/// The word of a statistic that has this page; the groups of relays have their own.
fn named(text: &str) -> Result<&'static str, String> {
    let words = statistics::words().filter(|word| *word != "groups-of-relays");
    let words: Vec<&'static str> = words.collect();
    // also as the page of all of them writes it: `Most cited events`
    let slug = text.to_lowercase().replace(' ', "-");
    let found = words.iter().find(|word| **word == slug);
    found.copied().ok_or_else(|| {
        let all = words.join(", ");
        format!("no statistic; they are {all}")
    })
}

impl Served for Statistic {
    const PATH: &'static str = "/statistic/{name}";
    const NAME: &'static str = "statistic";
    const SAYS: &'static str = "One statistic: its numbers, by month, and what they are made of";
    const EXAMPLE: &'static str = include_str!("../../tests/data/statistic.json");
    const NAMES: &'static [(&'static str, &'static str)] =
        &[("name", "Its word in the list of `/v1/statistics`.")];
    const CHOICES: &'static [Choice] = &statistics::CHOICES;
    const SECTIONS: &'static [Section] = statistics::SECTIONS;
    type Asked = (&'static str, Asked);
    type Answer = statistics::One;

    fn asked(names: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        let asked = chosen(Self::CHOICES, &[], p);
        let word = names.first().map_or("", String::as_str);
        let word = params::part("name", word, named)?;
        let is_its = |name: &str| statistics::choices(word).any(|choice| choice == name);
        let wrong: Vec<ProblemField> = asked
            .0
            .iter()
            .filter(|(name, _)| !is_its(name))
            .map(|(name, _)| ProblemField::new(name, format!("no choice of {word}")))
            .collect();
        match wrong.is_empty() {
            true => Ok((word, asked)),
            false => Err(invalid(wrong).into()),
        }
    }

    async fn answer(by: By<'_>, (word, asked): &Self::Asked) -> Result<statistics::One, Problem> {
        let answer = by.query().statistic(word, asked.clone(), by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &statistics::One, _: &Self::Asked) -> Page {
        statistics::one(answer)
    }
}
