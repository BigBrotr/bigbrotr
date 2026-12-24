//! `stats` with no question: the list of the statistics questions with what this installation can answer of them, and the
//! number that stands for each (docs/spec/api.md#res-stats-index).

use std::collections::BTreeSet;

use bigbrotr_core::doc::{
    Built, IndexItem, IndexOfStatsLinks, IndexParam, KeptState, Missing, MissingWord, Now,
    Question, QuestionLinks, StatsIndexDoc, StatsIndexFormat, StatsQuestion,
    questions_of_the_build,
};
use bigbrotr_core::{Kind, Level};

use super::frame::{Origin, Reads, Tables, states, written};
use super::headline::Log;
use super::{
    arrival_spread, author_volume, authors, delay, deletion_compliance, deletions, events,
    no_holder_left, overlap, relay, relay_reach, replication, selective_absence, spot_checks,
};
use crate::error::date;
use crate::{Budget, Query, ReadError};

/// Every question of the build. The headline log is read once for all of them.
pub async fn index(q: &Query, budget: Budget) -> Result<StatsIndexDoc, ReadError> {
    let r = Reads::new(q, budget);
    let of: Vec<(&StatsQuestion, &Built, Source)> = questions_of_the_build()
        .filter_map(|(question, built)| Some((question, built, Source::of(built.question)?)))
        .collect();
    let written = written(&r.within(q.unrecorded_days(r.rest)).await?);
    let tables = of.iter().map(|(_, _, source)| source.tables);
    let tables = tables.flat_map(|tables| tables.needed.iter().chain(tables.daily));
    let tables: BTreeSet<&str> = tables.chain(written).copied().collect();
    let tables: Vec<&str> = tables.into_iter().collect();
    let states = states(r, &[&tables]).await?;
    let done = |table: &str| states.get(table).map_or(0, |state| state.done_ins);
    let has_census = r.within(async { Ok(q.runs_census().await?) }).await?;
    // why there is no number of `kinds` from `source`, as `Frame::known` says it; `None`: it is known that none exists
    let cause = |source: &Source, kinds: &[u16]| {
        let is_skipped = |k: &u16| q.kinds.level(Kind(*k)) == Level::Skip;
        if source.tables.origin == Origin::Census {
            (!has_census).then_some(MissingWord::NotMeasured)
        } else if !q.collect.runs || !kinds.is_empty() && kinds.iter().all(is_skipped) {
            Some(MissingWord::NotCollected)
        } else {
            let can_lack = source.tables.origin == Origin::Sightings && !source.names_the_month;
            (can_lack && !written.is_empty()).then_some(MissingWord::NotRecorded)
        }
    };
    let can_be_empty = |(_, _, source): &&(_, _, Source)| cause(source, source.kinds).is_some();
    let with_items = with_items(r, of.iter().filter(can_be_empty)).await?;
    let log = Log::read(r, u16::MAX).await?;

    let mut missing = Missing::default();
    let mut items = Vec::new();
    for (question, built, source) in &of {
        let word = built.question.word();
        let of_sightings = source.tables.origin == Origin::Sightings;
        let written = written.iter().filter(|_| of_sightings);
        let written: Vec<&str> = written.copied().collect();
        let mut needed = source.tables.needed.iter().chain(&written);
        let newest = source.tables.newest(built.question, &written, done);
        let newest = needed.all(|table| done(table) > 0).then_some(newest);
        let of_census = source.tables.origin == Origin::Census;
        let why = if newest.is_none() {
            Some(MissingWord::NotMeasured)
        } else if with_items.contains(word) && !of_census {
            None
        } else {
            cause(source, source.kinds)
        };
        let now = now(&log, built);
        // the number of a question that cannot be answered is missing with it
        let no_now = built.headline.filter(|_| now.is_none() && why.is_none());
        let no_now = no_now.map(|(_, args)| {
            let word = cause(source, &kinds_of(args)).unwrap_or(MissingWord::NotMeasured);
            (format!("{}.now", built.question.word()), word)
        });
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
            axis: built.axis,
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
            complete_to: newest.map(|day| date(day.into())),
            now: now.map(|(now, _)| now),
            links,
        });
        let why = why.map(|why| (word.to_owned(), why));
        missing.0.extend(why.or(no_now));
    }
    Ok(StatsIndexDoc {
        format: StatsIndexFormat::V1,
        items,
        missing,
        links: IndexOfStatsLinks::default(),
    })
}

/// Where the items of a question come from.
struct Source {
    tables: &'static Tables,
    /// A `FROM` that has a row when the question, asked with no filter, has an item. The rows of a table that grows with
    /// the days or the pairs of the relays do not fit a request, so it reads a part that is enough.
    item: &'static str,
    /// The kinds that it counts; empty for every kind.
    kinds: &'static [u16],
    /// A month that is not recorded is an item of its document, so the list is always known.
    names_the_month: bool,
}

impl Source {
    /// `None` for a question of another release, and for the summary.
    fn of(question: Question) -> Option<Source> {
        let of = |tables, item| Source {
            tables,
            item,
            kinds: &[],
            names_the_month: false,
        };
        let by_month = |tables, item| Source {
            names_the_month: true,
            ..of(tables, item)
        };
        Some(match question {
            Question::Events => of(&events::TABLES, "bigbrotr.kind_day WHERE n > 0"),
            Question::Replication(_) => of(
                &replication::SEEN,
                "(SELECT delta FROM bigbrotr.replication LIMIT 1000000) WHERE delta > 0",
            ),
            Question::Authors => of(&authors::TABLES, "bigbrotr.active_authors WHERE n > 0"),
            Question::AuthorVolume => of(&author_volume::TABLES, "bigbrotr.author_volume_month"),
            Question::Delay => of(
                &delay::TABLES,
                "bigbrotr.kind_day WHERE n > 0 AND kind != 1059",
            ),
            Question::Deletions => Source {
                kinds: &deletions::KINDS,
                ..of(
                    &deletions::TABLES,
                    "bigbrotr.kind_day WHERE n > 0 AND kind IN (5, 62)",
                )
            },
            // a relay has one row with itself for each month: of a million rows some are pairs
            Question::Overlap => of(
                &overlap::TABLES,
                "(SELECT r1, r2, n FROM bigbrotr.overlap LIMIT 1000000) WHERE r1 != r2 AND n > 0",
            ),
            Question::Relay => of(&relay::TABLES, "bigbrotr.relay_span"),
            Question::ArrivalSpread => by_month(
                &arrival_spread::TABLES,
                "bigbrotr.arrival_spread WHERE n > 0",
            ),
            Question::SpotChecks => of(
                &spot_checks::TABLES,
                "bigbrotr.id_checks WHERE claim != 'deleted_target'",
            ),
            Question::DeletionCompliance => Source {
                kinds: &deletions::KINDS,
                ..by_month(&deletion_compliance::TABLES, "bigbrotr.deletion_compliance")
            },
            Question::NoHolderLeft => by_month(&no_holder_left::TABLES, "bigbrotr.no_holder_left"),
            Question::SelectiveAbsence => {
                by_month(&selective_absence::TABLES, "bigbrotr.selective_absence")
            }
            Question::RelayReach => of(&relay_reach::TABLES, "bigbrotr.relay_reach"),
            Question::Zaps | Question::Summary => return None,
        })
    }
}

/// The kinds of a headline, from the arguments of its request; empty for every kind.
fn kinds_of(args: &[(&str, &str)]) -> Vec<u16> {
    let kinds = args.iter().filter(|(name, _)| *name == "kinds");
    let kinds = kinds.flat_map(|(_, kinds)| kinds.split(','));
    kinds.filter_map(|kind| kind.parse().ok()).collect()
}

/// The words of the questions that have an item.
async fn with_items<'a>(
    r: Reads<'_>,
    of: impl Iterator<Item = &'a (&'a StatsQuestion, &'a Built, Source)>,
) -> Result<BTreeSet<String>, ReadError> {
    let one = |(_, built, source): &(&StatsQuestion, &Built, Source)| {
        let word = built.question.word();
        format!("(SELECT '{word}' FROM {} LIMIT 1)", source.item)
    };
    let sql: Vec<String> = of.map(one).collect();
    if sql.is_empty() {
        return Ok(BTreeSet::new());
    }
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
