//! Relays beside each other: two to four of them, and the groups by company, country, software and operator.

use bigbrotr_core::url::RelayUrl;
use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_pages::{compare, groups};

use super::relay::named;
use super::{By, Section, Served, chosen, limit};
use crate::http::Problem;
use crate::http::params::{self, Params};

pub(crate) struct Compare;
pub(crate) struct Groups;

impl Served for Compare {
    const PATH: &'static str = "/compare";
    const NAME: &'static str = "compare";
    const SAYS: &'static str =
        "Two to four relays, side by side, and the events that they have in common";
    const EXAMPLE: &'static str = include_str!("../../tests/data/compare.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &compare::CHOICES;
    const WORDS: &'static [&'static str] = &["relay", "with", "and", "and_also"];
    const SECTIONS: &'static [Section] = compare::SECTIONS;
    type Asked = (Vec<RelayUrl>, Asked);
    type Answer = compare::Compare;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        let twice = p.values("relay").len() > 1;
        let twice = twice.then(|| p.all("relay"));
        let asked = chosen(Self::CHOICES, &[], p);
        if let Some(relays) = twice {
            let meant = compare::address(relays.iter().map(String::as_str));
            let reason = format!("it names the first relay alone. These relays are at {meant}");
            return Err(params::refused("relay", &reason).into());
        }
        let urls = asked
            .0
            .iter()
            .filter(|(name, _)| *name != "as_of")
            .map(|(name, relay)| params::part(name, relay, named));
        Ok((urls.collect::<Result<_, _>>()?, asked))
    }

    async fn answer(by: By<'_>, (urls, asked): &Self::Asked) -> Result<compare::Compare, Problem> {
        let answer = by.query().compare(urls, asked.clone(), by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &compare::Compare, _: &Self::Asked) -> Page {
        compare::page(answer)
    }
}

impl Served for Groups {
    const PATH: &'static str = "/groups-of-relays";
    const NAME: &'static str = "groups_of_relays";
    const SAYS: &'static str =
        "The relays by hosting company, country, software, operator and the NIPs that they state";
    const EXAMPLE: &'static str = include_str!("../../tests/data/groups.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &groups::CHOICES;
    const SECTIONS: &'static [Section] = groups::SECTIONS;
    type Asked = (Asked, u16);
    type Answer = groups::Groups;

    fn asked(_: &[String], list: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        let mut asked = chosen(Self::CHOICES, &["after"], p);
        let list = list.filter(|list| groups::LISTS.contains(&list.as_str()));
        asked.0.extend(list.map(|list| ("list", list)));
        Ok((asked, limit(p)))
    }

    async fn answer(by: By<'_>, (asked, limit): &Self::Asked) -> Result<groups::Groups, Problem> {
        let answer = by.query().groups(asked.clone(), *limit, by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &groups::Groups, _: &Self::Asked) -> Page {
        groups::page(answer)
    }
}
