//! The names of tags, one tag, and one value of it.

use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_pages::{tag, tags};

use super::{By, Section, Served, chosen, limit};
use crate::http::Problem;
use crate::http::params::Params;

pub(crate) struct Tags;
pub(crate) struct Tag;
pub(crate) struct Value;

impl Served for Tags {
    const PATH: &'static str = "/tags";
    const NAME: &'static str = "tags.place";
    const SAYS: &'static str = "The names of tags, and the values that most pubkeys use";
    const EXAMPLE: &'static str = include_str!("../../tests/data/tags.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &tags::CHOICES;
    const SECTIONS: &'static [Section] = tags::SECTIONS;
    type Asked = (Asked, u16);
    type Answer = tags::Tags;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        Ok((chosen(Self::CHOICES, &["after"], p), limit(p)))
    }

    async fn answer(by: By<'_>, (asked, limit): &Self::Asked) -> Result<tags::Tags, Problem> {
        let answer = by.query().tags(asked.clone(), *limit, by.budget());
        Ok(answer.await?)
    }

    fn page(answer: &tags::Tags, _: &Self::Asked) -> Page {
        tags::page(answer)
    }
}

impl Served for Tag {
    const PATH: &'static str = "/tag/{name}";
    const NAME: &'static str = "tag.place";
    const SAYS: &'static str = "One tag: the events that have it, their kinds and its values";
    const EXAMPLE: &'static str = include_str!("../../tests/data/tag.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[("name", "The name of the tag: `t`.")];
    const CHOICES: &'static [Choice] = &tag::CHOICES;
    const SECTIONS: &'static [Section] = tag::SECTIONS;
    type Asked = (String, Asked, u16);
    type Answer = tag::Tag;

    fn asked(names: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        let name = names.first().cloned().unwrap_or_default();
        Ok((name, chosen(Self::CHOICES, &["after"], p), limit(p)))
    }

    async fn answer(by: By<'_>, (name, asked, limit): &Self::Asked) -> Result<tag::Tag, Problem> {
        let answer = by.query().tag(name, asked.clone(), *limit, by.budget());
        Ok(answer.await?)
    }

    fn page(answer: &tag::Tag, _: &Self::Asked) -> Page {
        tag::page(answer)
    }
}

impl Served for Value {
    const PATH: &'static str = "/tag/{name}/{value}";
    const NAME: &'static str = "value.place";
    const SAYS: &'static str = "One value of a tag, as a hashtag: its events by time and by kind";
    const EXAMPLE: &'static str = include_str!("../../tests/data/value.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[
        ("name", "The name of the tag: `t`."),
        ("value", "The value, as the events have it: `newyear`."),
    ];
    const SECTIONS: &'static [Section] = tag::SECTIONS_OF_A_VALUE;
    type Asked = (String, String);
    type Answer = tag::Value;

    fn asked(names: &[String], _: Option<String>, _: &mut Params) -> Result<Self::Asked, Problem> {
        let name = |n: usize| names.get(n).cloned().unwrap_or_default();
        Ok((name(0), name(1)))
    }

    async fn answer(by: By<'_>, (tag, value): &Self::Asked) -> Result<tag::Value, Problem> {
        Ok(by.query().tag_value(tag, value, by.budget()).await?)
    }

    fn page(answer: &tag::Value, _: &Self::Asked) -> Page {
        tag::value_page(answer)
    }
}
