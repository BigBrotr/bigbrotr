//! The old list of the questions shows one of `core::questions`: what it can say of it is in its answer. This goes with the
//! list.

use bigbrotr_core::doc::{Built, IndexItem, MissingWord, StatsQuestion, WhyNone};
use bigbrotr_core::questions::{Asked, QUESTIONS, Question};

use super::frame::Reads;
use super::index::item_of;
use crate::ReadError;
use crate::question::ask;

/// The question that answers `built`; `None`: an old one.
pub(super) fn of(built: &Built) -> Option<&'static Question> {
    let mut questions = QUESTIONS.iter().copied();
    questions.find(|question| question.name == built.question.word())
}

/// Its entry, and why it has no number here.
pub(super) async fn item(
    r: Reads<'_>,
    (question, built): (&StatsQuestion, &Built),
    of: &Question,
) -> Result<(IndexItem, Option<(String, MissingWord)>), ReadError> {
    let asked = Asked {
        limit: 1,
        ..Asked::nothing(of)
    };
    let answer = Box::pin(ask(r.q, of, &asked, r.rest.left())).await?;
    let (why, first_day) = match answer.why_none {
        None | Some(WhyNone::NothingFound) => (None, None),
        Some(WhyNone::NotCollected) => (Some(MissingWord::NotCollected), None),
        Some(WhyNone::NotRecorded) => (Some(MissingWord::NotRecorded), None),
        Some(WhyNone::NotCountedYet { first_day }) => (Some(MissingWord::NotYet), first_day),
    };
    let item = IndexItem {
        available: why.is_none(),
        complete_to: answer.as_of.filter(|_| why != Some(MissingWord::NotYet)),
        first_day,
        ..item_of(question, built)
    };
    Ok((item, why.map(|why| (of.name.to_owned(), why))))
}
