//! The first page, and what changed.

use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_pages::{changes, overview};

use super::{By, Section, Served, chosen, limit};
use crate::http::Problem;
use crate::http::params::Params;

pub(crate) struct Overview;
pub(crate) struct Changes;

impl Served for Overview {
    const PATH: &'static str = "/";
    const DATA: &'static str = "/overview";
    const NAME: &'static str = "overview";
    const SAYS: &'static str =
        "The first page: what is held, on how many relays it is, and what changed this week";
    const EXAMPLE: &'static str = include_str!("../../tests/data/overview.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const SECTIONS: &'static [Section] = overview::SECTIONS;
    type Asked = ();
    type Answer = overview::Overview;

    fn asked(_: &[String], _: Option<String>, _: &mut Params) -> Result<(), Problem> {
        Ok(())
    }

    async fn answer(by: By<'_>, (): &()) -> Result<overview::Overview, Problem> {
        let answer = by.query().overview(&by.app.installation, by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &overview::Overview, (): &()) -> Page {
        overview::page(answer)
    }
}

impl Served for Changes {
    const PATH: &'static str = "/changes";
    const NAME: &'static str = "changes";
    const SAYS: &'static str =
        "What changed in a week or a month: relays that came and went, and copies that are gone";
    const EXAMPLE: &'static str = include_str!("../../tests/data/changes.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &changes::CHOICES;
    const SECTIONS: &'static [Section] = changes::SECTIONS;
    type Asked = (Asked, u16);
    type Answer = changes::Changes;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        Ok((chosen(Self::CHOICES, &["after"], p), limit(p)))
    }

    async fn answer(by: By<'_>, (asked, limit): &Self::Asked) -> Result<changes::Changes, Problem> {
        let answer = by.query().changes(asked.clone(), *limit, by.budget());
        Ok(Box::pin(answer).await?)
    }

    fn page(answer: &changes::Changes, _: &Self::Asked) -> Page {
        changes::page(answer)
    }
}
