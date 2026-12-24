//! `stats` with no question: the list of the statistics questions with what this installation can answer of them, and the
//! number that stands for each (docs/spec/api.md#res-stats-index).

use std::collections::BTreeSet;

use bigbrotr_core::doc::{
    Axis, Built, IndexItem, IndexOfStatsLinks, IndexParam, KeptState, Missing, MissingWord, Now,
    Question, QuestionLinks, StatsIndexDoc, StatsIndexFormat, StatsQuestion,
    questions_of_the_build,
};
use bigbrotr_core::{Kind, Level};

use super::frame::{Reads, Tables, states};
use super::headline::{Log, days};
use super::{author_volume, authors, delay, deletions, events, overlap, relay, replication};
use crate::error::date;
use crate::{Budget, Query, ReadError};

/// Every question of the build, at the time of the request `now_ms`. The headline log is read once for all of them.
pub async fn index(q: &Query, now_ms: i64, budget: Budget) -> Result<StatsIndexDoc, ReadError> {
    let r = Reads::new(q, budget);
    let of: Vec<(&StatsQuestion, &Built, Source)> = questions_of_the_build()
        .filter_map(|(question, built)| Some((question, built, Source::of(built.question)?)))
        .collect();
    let needed: BTreeSet<&str> = of
        .iter()
        .flat_map(|(_, _, source)| source.tables.needed)
        .copied()
        .collect();
    let needed: Vec<&str> = needed.into_iter().collect();
    let states = states(r, &[&needed]).await?;
    let with_items = with_items(r, &of).await?;
    let is_unrecorded = !r.within(q.unrecorded_days(r.rest)).await?.is_empty();
    let log = match days(r).await? {
        Some((_, newest)) => Some(Log::read(r, newest).await?),
        None => None,
    };

    let mut missing = Missing::default();
    let mut items = Vec::new();
    for (question, built, source) in &of {
        let word = built.question.word();
        let done = source.tables.needed.iter();
        let done = done.map(|table| states.get(*table).map_or(0, |state| state.done_ins));
        let done = done.min().filter(|day| *day > 0);
        let why = if done.is_none() {
            Some(MissingWord::NotMeasured)
        } else if with_items.contains(word) {
            None
        } else {
            let is_skipped = |k: &u16| q.kinds.level(Kind(*k)) == Level::Skip;
            let is_never_stored = !source.kinds.is_empty() && source.kinds.iter().all(is_skipped);
            if is_never_stored || !q.collect.runs {
                Some(MissingWord::NotCollected)
            } else {
                (source.tables.sightings && is_unrecorded).then_some(MissingWord::NotRecorded)
            }
        };
        let now = log.as_ref().and_then(|log| now(log, built));
        let links = QuestionLinks {
            self_: (built.question != Question::Relay).then(|| format!("/v1/stats/{word}")),
            now: now.as_ref().map(|(_, link)| link.clone()),
            methods: format!("/docs/methods#{word}"),
        };
        items.push(IndexItem {
            question: word.to_owned(),
            theme: question.theme,
            meaning: question.meaning.to_owned(),
            counts: question.counted,
            axis: Axis::CreatedAt,
            periods: built.periods.to_vec(),
            params: built.params.iter().map(IndexParam::from).collect(),
            denominator: built.denominator.map(str::to_owned),
            as_of: if built.question.per_insert_day() {
                KeptState::PerInsertDay
            } else {
                KeptState::LastState
            },
            views: built.views.iter().map(|view| (*view).to_owned()).collect(),
            available: why.is_none(),
            complete_to: done.map(|day| date(day.into())),
            now: now.map(|(now, _)| now),
            links,
        });
        missing.0.extend(why.map(|why| (word.to_owned(), why)));
    }
    Ok(StatsIndexDoc {
        format: StatsIndexFormat::V1,
        items,
        missing,
        links: IndexOfStatsLinks::default(),
        as_of_ms: now_ms,
    })
}

/// Where the items of a question come from.
struct Source {
    tables: &'static Tables,
    /// SQL that has a row when the question, asked with no filter, has an item.
    item: &'static str,
    /// The kinds that it counts; empty for every kind.
    kinds: &'static [u16],
}

impl Source {
    /// `None` for a question of another release, and for the summary.
    fn of(question: Question) -> Option<Source> {
        let of = |tables, item| Source {
            tables,
            item,
            kinds: &[],
        };
        Some(match question {
            Question::Events => of(&events::TABLES, "kind_day WHERE n > 0"),
            Question::Replication(_) => of(&replication::SEEN, "replication WHERE delta > 0"),
            Question::Authors => of(&authors::TABLES, "active_authors WHERE n > 0"),
            Question::AuthorVolume => of(&author_volume::TABLES, "author_volume_month"),
            Question::Delay => of(&delay::TABLES, "kind_day WHERE n > 0 AND kind != 1059"),
            Question::Deletions => Source {
                tables: &deletions::TABLES,
                item: "kind_day WHERE n > 0 AND kind IN (5, 62)",
                kinds: &deletions::KINDS,
            },
            Question::Overlap => of(&overlap::TABLES, "overlap WHERE r1 != r2 AND n > 0"),
            Question::Relay => of(&relay::TABLES, "relay_day WHERE n > 0"),
            _ => return None,
        })
    }
}

/// The words of the questions that have an item.
async fn with_items(
    r: Reads<'_>,
    of: &[(&StatsQuestion, &Built, Source)],
) -> Result<BTreeSet<String>, ReadError> {
    let one = |(_, built, source): &(&StatsQuestion, &Built, Source)| {
        let word = built.question.word();
        format!("(SELECT '{word}' FROM bigbrotr.{} LIMIT 1)", source.item)
    };
    let sql: Vec<String> = of.iter().map(one).collect();
    let sql = sql.join(" UNION ALL ");
    let found: Vec<String> = r.rows("questions with an answer", &sql, &[]).await?;
    Ok(found.into_iter().collect())
}

/// The newest period of the headline of the question, and the request that holds the same number.
fn now(log: &Log, built: &Built) -> Option<(Now, String)> {
    let (headline, _) = built.headline?;
    let entry = log.newest(headline)?;
    let item = log.item(entry);
    let now = Now {
        start: item.start?,
        field: built.field?.to_owned(),
        value: item.last.value,
        unit: item.unit,
        change: item.change,
        coverage_changed: item.coverage_changed,
        as_of: item.last.as_of,
        series: log.series(headline),
        low_coverage: item.coverage.map(|c| c.low_coverage),
    };
    Some((now, item.links.now?))
}
