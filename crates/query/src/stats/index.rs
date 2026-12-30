//! `stats` with no question: the list of the statistics questions with what this installation can answer of them, and the
//! number that stands for each (docs/spec/api.md#res-stats-index).

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    Built, IndexItem, IndexOfStatsLinks, IndexParam, KeptState, Missing, MissingWord, Now, Period,
    Question, QuestionLinks, Reference, StatsIndexDoc, StatsIndexFormat, StatsQuestion,
    questions_of_the_build,
};

use super::ask::{Range, next_month};
use super::frame::{ByRun, Origin, Reads, Tables, first_off, runs, states, written};
use super::headline::Log;
use super::{
    arrival_spread, author_volume, authors, cited, delay, deletion_compliance, deletions, events,
    no_holder_left, one_group, overlap, relay, relay_census, relay_reach, replication,
    selective_absence, spot_checks, zaps,
};
use crate::error::date;
use crate::kept::Rests;
use crate::provenance::Days;
use crate::{Budget, Query, ReadError};

/// A month that no row has: a list of SQL has one item at least, and 0 stands for the months before 2020.
const NO_MONTH: &str = "999999";

/// The questions that the build answers, each with a route of its own.
pub fn questions() -> impl Iterator<Item = (&'static StatsQuestion, &'static Built)> {
    questions_of_the_build().filter(|(_, built)| Source::of(built.question).is_some())
}

/// Every question that the build answers.
pub async fn index(q: &Query, budget: Budget) -> Result<StatsIndexDoc, ReadError> {
    let r = Reads::new(q, budget);
    let read = Box::pin(read(r));
    let mut doc = q
        .kept("the index", Rests::OnClosedDays, budget, read)
        .await?;
    // a question of a role that is off is complete to yesterday with no day counted
    if !doc.items.iter().any(|i| i.available) {
        // the wait is of now, so no kept answer has it
        doc.first_count = Some(r.within(q.first_count(&[], r.rest)).await?);
    }
    Ok(doc)
}

/// `index` from the tables, with no `first_count`. The headline log is read once for all of the questions.
async fn read(r: Reads<'_>) -> Result<StatsIndexDoc, ReadError> {
    let q = r.q;
    let of: Vec<(&StatsQuestion, &Built, Source)> = questions_of_the_build()
        .filter_map(|(question, built)| Some((question, built, Source::of(built.question)?)))
        .collect();
    let off = r.within(q.unrecorded_days(r.rest)).await?;
    let written = written(&off);
    let has_census = !Origin::Census.is_off(r).await?;
    let mut states = BTreeMap::new();
    for (of_census, is_off) in [(false, !q.collect.runs), (true, !has_census)] {
        let tables = of.iter().map(|(_, _, source)| source.tables);
        let tables = tables.filter(|tables| (tables.origin == Origin::Census) == of_census);
        let tables = tables.flat_map(|tables| tables.needed.iter().chain(tables.daily));
        let written = written.iter().filter(|_| !of_census);
        let tables: BTreeSet<&str> = tables.chain(written).copied().collect();
        let tables: Vec<&str> = tables.into_iter().collect();
        states.extend(self::states(r, &[&tables], is_off).await?.0);
    }
    let done = |table: &str| states.get(table).map_or(0, |state| state.done_ins);
    let periods = r.periods().await?;
    let first_spread = arrival_spread::first_day(r, done("arrival_spread")).await?;
    // of an old installation only the table is behind: its rows come with the next count
    let days = states.values().map(|state| state.done_ins);
    let last_day = days.filter(|day| *day > 0).max();
    let of_week = first_spread.filter(|first| last_day.is_some_and(|last| *first > last));
    // why there is no number of `kinds` from `source`, as `Frame::known` says it, with the word of its wait; `None`: it is
    // known that none exists. `is_lost`: a month that the document asks for is not recorded
    let cause = |source: &Source, kinds: &[u16], wait: Option<MissingWord>, is_lost: bool| {
        if source.tables.origin == Origin::Census {
            (!has_census).then_some(MissingWord::NotMeasured)
        } else if q.skips(kinds) || !q.collect.runs && wait.is_none() {
            Some(MissingWord::NotCollected)
        } else {
            is_lost.then_some(MissingWord::NotRecorded).or(wait)
        }
    };
    // the same of what a question needs beside its kinds: the references and the targets are in the tags of their events,
    // and an event has 7 days to arrive on other relays
    let lacks = |question: Question| match question {
        Question::Cited => cited::unknown(q, &periods, done("cited_day"), Reference::Any),
        Question::DeletionCompliance | Question::NoHolderLeft | Question::SelectiveAbsence => {
            deletion_compliance::unknown(q, &periods)
        }
        Question::Zaps => zaps::unknown(q),
        Question::ArrivalSpread => first_spread.map(|_| MissingWord::NotYet),
        _ => None,
    };
    let can_be_empty = |(_, built, source): &&(_, &Built, Source)| {
        let can_lack = source.tables.origin == Origin::Sightings && !off.is_empty();
        cause(source, source.kinds, None, can_lack).is_some() || lacks(built.question).is_some()
    };
    let mut can_have = Vec::new();
    let mut lost = BTreeSet::new();
    for (_, built, source) in of.iter().filter(can_be_empty) {
        let word = built.question.word();
        let newest = source.tables.newest(built.question, written, done);
        let (first, last) = recent(newest);
        let off = not_recorded(r, source, &off, (first, last), newest).await?;
        let months = std::iter::successors(Some(first), |month| Some(next_month(*month)));
        let months = months.take_while(|month| *month <= last);
        let recorded = months.filter(|month| !off.contains(month));
        let recorded = recorded.map(|month| month.to_string());
        let recorded: Vec<String> = recorded.chain([NO_MONTH.to_owned()]).collect();
        can_have.push((
            word,
            source.item.replace("{recorded}", &recorded.join(", ")),
        ));
        lost.extend((!off.is_empty()).then_some(word));
    }
    let with_items = with_items(r, &can_have).await?;
    // a question with no parameter asks for the recent months
    let mut uncounted = BTreeMap::new();
    for (_, built, source) in &of {
        let table = source.tables.needed[0];
        let Some((by, state)) = source.tables.by_run.zip(states.get(table)) else {
            continue;
        };
        let day = state.done_ins;
        let asked = recent(day);
        if day == 0 || !runs(r, (table, by.month), asked).await?.is_empty() {
            continue;
        }
        let why = r.uncounted((table, by), asked, state).await?;
        uncounted.extend(why.map(|why| (built.question.word(), why.word())));
    }
    let failures = q.failed(r.rest).await;
    let log = Log::read(r, u16::MAX).await?;
    let lacking: BTreeMap<_, _> = log.missing(r).await?.into_iter().collect();

    let mut missing = Missing::default();
    let mut items = Vec::new();
    for (question, built, source) in &of {
        let word = built.question.word();
        let of_sightings = source.tables.origin == Origin::Sightings;
        let written = written.iter().filter(|_| of_sightings);
        let written: Vec<&str> = written.copied().collect();
        let mut needed = source.tables.needed.iter().chain(&written);
        let all = |table: &str| source.tables.needed.contains(&table) || written.contains(&table);
        let newest = source.tables.newest(built.question, &written, done);
        let newest = needed.all(|table| done(table) > 0).then_some(newest);
        let of_census = source.tables.origin == Origin::Census;
        let wait = uncounted.get(word).copied();
        let is_lost = lost.contains(word);
        let cause_of_kinds = cause(source, source.kinds, wait, is_lost);
        let lacks = lacks(built.question);
        let has_items = with_items.contains(word) && !of_census;
        let why = match built.question {
            _ if newest.is_none() => {
                let lacks = |table: &str| all(table) && done(table) == 0;
                let (failed, _) = failures.among(lacks, None);
                Some(failed.map_or(MissingWord::NotYet, |_| MissingWord::Failed))
            }
            Question::Cited
            | Question::Zaps
            | Question::NoHolderLeft
            | Question::SelectiveAbsence
                if lacks.is_some() =>
            {
                lacks
            }
            _ if has_items => None,
            Question::ArrivalSpread => cause_of_kinds.or(lacks),
            _ => lacks.or(cause_of_kinds),
        };
        let now = now(&log, built);
        // The number of a question that cannot be answered is missing with it.
        let no_now = built.headline.filter(|_| now.is_none() && why.is_none());
        let no_now = no_now.and_then(|(name, args)| {
            let word = cause(source, &kinds_of(args), None, is_lost);
            let word = word.or(lacking.get(&name).copied())?;
            Some((format!("{}.now", built.question.word()), word))
        });
        let links = QuestionLinks {
            self_: (built.question != Question::Relay).then(|| format!("/v1/stats/{word}")),
            now: now.as_ref().map(|(_, link)| link.clone()),
            methods: built.question.methods(),
        };
        items.push(IndexItem {
            question: word.to_owned(),
            theme: question.theme,
            asks: question.asks.to_owned(),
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
            complete_to: newest
                .filter(|_| !matches!(why, Some(MissingWord::NotYet | MissingWord::Failed)))
                .map(|day| date(day.into())),
            first_day: of_week
                .filter(|_| why == Some(MissingWord::NotYet))
                .filter(|_| built.question == Question::ArrivalSpread)
                .map(|day| date(day.into())),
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
        first_count: None,
        links: IndexOfStatsLinks::default(),
    })
}

/// Where the items of a question come from.
struct Source {
    tables: &'static Tables,
    /// A `FROM` that has a row when the question, asked with no filter, has an item. The rows of a table that grows with
    /// the days or the pairs of the relays do not fit a request, so it reads a part that is enough. `{recorded}`: the months
    /// of such a request that have their number of sightings.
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
            Question::Events => of(&events::TABLES, "bigbrotr.kind_day WHERE n > 0"),
            Question::Replication(_) => of(
                &replication::SEEN,
                "(SELECT delta FROM bigbrotr.replication WHERE month IN ({recorded}) LIMIT 1000000) WHERE delta > 0",
            ),
            Question::Authors => of(&authors::TABLES, "bigbrotr.active_authors WHERE n > 0"),
            Question::AuthorVolume => of(&author_volume::TABLES, "bigbrotr.author_volume_month"),
            Question::Cited => Source {
                kinds: Reference::Any.kinds(),
                ..of(&cited::TABLES, "bigbrotr.cited_day WHERE ref = 'any'")
            },
            Question::Delay => of(
                &delay::TABLES,
                "bigbrotr.kind_day WHERE n > 0 AND kind != 1059 AND toYYYYMM(day) IN ({recorded})",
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
                "(SELECT r1, r2, n FROM bigbrotr.overlap WHERE month IN ({recorded}) LIMIT 1000000) \
                 WHERE r1 != r2 AND n > 0",
            ),
            Question::Relay => of(&relay::TABLES, "bigbrotr.relay_span"),
            Question::ArrivalSpread => of(
                &arrival_spread::TABLES,
                "bigbrotr.arrival_spread WHERE n > 0 AND month IN ({recorded})",
            ),
            Question::SpotChecks => of(
                &spot_checks::TABLES,
                "bigbrotr.id_checks WHERE claim != 'deleted_target'",
            ),
            Question::DeletionCompliance => Source {
                kinds: &deletions::KINDS,
                ..of(
                    &deletion_compliance::TABLES,
                    "bigbrotr.deletion_compliance WHERE month IN ({recorded})",
                )
            },
            Question::NoHolderLeft => of(
                &no_holder_left::TABLES,
                "bigbrotr.no_holder_left WHERE month IN ({recorded})",
            ),
            Question::SelectiveAbsence => of(
                &selective_absence::TABLES,
                "bigbrotr.selective_absence WHERE month IN ({recorded})",
            ),
            Question::RelayReach => of(&relay_reach::TABLES, "bigbrotr.relay_reach"),
            Question::RelayCensus => of(&relay_census::TABLES, "bigbrotr.relay_census_day"),
            Question::OneGroup => of(
                &one_group::TABLES,
                "bigbrotr.holder_month WHERE dim = 'cover' AND toYYYYMM(month) IN ({recorded})",
            ),
            Question::Zaps => Source {
                kinds: Reference::Zap.kinds(),
                ..of(&zaps::TABLES, "bigbrotr.zap_signer_month")
            },
            Question::Summary => return None,
        })
    }
}

/// The kinds of a headline, from the arguments of its request; empty for every kind.
fn kinds_of(args: &[(&str, &str)]) -> Vec<u16> {
    let kinds = args.iter().filter(|(name, _)| *name == "kinds");
    let kinds = kinds.flat_map(|(_, kinds)| kinds.split(','));
    kinds.filter_map(|kind| kind.parse().ok()).collect()
}

/// The first and the last month of a question that is asked with no parameter, when its last insert day is `newest`.
fn recent(newest: u16) -> (u32, u32) {
    Range::default()
        .with_its_start(Period::Month, newest)
        .months(newest)
}

/// Of the months `asked`, those that the document of the question of `source` leaves out as not recorded.
async fn not_recorded(
    r: Reads<'_>,
    source: &Source,
    off: &[Days],
    asked: (u32, u32),
    newest: u16,
) -> Result<BTreeSet<u32>, ReadError> {
    let tables = source.tables;
    if tables.origin != Origin::Sightings {
        return Ok(BTreeSet::new());
    }
    let mut months = first_off(r, off, asked, newest).await?;
    if let Some(ByRun { month, .. }) = tables.by_run {
        // a run has the events of its month up to its own day
        let runs = runs(r, (tables.needed[0], month), asked).await?;
        months.retain(|month, day| *day <= *runs.get(month).unwrap_or(&newest));
    }
    Ok(months.into_keys().collect())
}

/// Of the questions `of`, each with the `FROM` of its items, the words of those that have an item.
async fn with_items(r: Reads<'_>, of: &[(&str, String)]) -> Result<BTreeSet<String>, ReadError> {
    if of.is_empty() {
        return Ok(BTreeSet::new());
    }
    let one = |(word, item): &(&str, String)| format!("(SELECT '{word}' FROM {item} LIMIT 1)");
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
