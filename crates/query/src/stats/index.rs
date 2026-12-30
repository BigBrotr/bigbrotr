//! `stats` with no question: the list of the statistics questions with what this installation can answer of them, and the
//! number that stands for each (docs/spec/api.md#res-stats-index).

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    Built, IndexItem, IndexOfStatsLinks, IndexParam, KeptState, Missing, MissingWord, Now, Period,
    Question, QuestionLinks, Reference, StatsIndexDoc, StatsIndexFormat, StatsQuestion,
    questions_of_the_build,
};

use super::ask::Range;
use super::frame::{ByRun, Origin, Reads, Tables, first_off, runs, states, written};
use super::headline::Log;
use super::{
    arrival_spread, author_volume, authors, cited, delay, deletion_compliance, deletions, events,
    no_holder_left, one_group, overlap, relay, relay_census, relay_reach, replication,
    selective_absence, spot_checks, zaps,
};
use crate::error::date;
use crate::failed;
use crate::kept::Rests;
use crate::provenance::Days;
use crate::{Budget, Query, ReadError};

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
    // known that none exists
    let cause = |source: &Source, kinds: &[u16], wait: Option<MissingWord>| {
        if source.tables.origin == Origin::Census {
            (!has_census).then_some(MissingWord::NotMeasured)
        } else if q.skips(kinds) || !q.collect.runs && wait.is_none() {
            Some(MissingWord::NotCollected)
        } else {
            let can_lack = source.tables.origin == Origin::Sightings && !source.names_the_month;
            let lacks = can_lack && !written.is_empty();
            lacks.then_some(MissingWord::NotRecorded).or(wait)
        }
    };
    // the same of what a question needs beside its kinds: the references and the targets are in the tags of their events,
    // and an event has 7 days to arrive on other relays
    let lacks = |question: Question| match question {
        Question::Cited => cited::unknown(q, &periods, done("cited_day"), Reference::Any),
        Question::DeletionCompliance => deletion_compliance::unknown(q, &periods),
        Question::Zaps => zaps::unknown(q),
        Question::ArrivalSpread => first_spread.map(|_| MissingWord::NotYet),
        _ => None,
    };
    let can_be_empty = |(_, built, source): &&(_, &Built, Source)| {
        cause(source, source.kinds, None).is_some() || lacks(built.question).is_some()
    };
    let mut can_have = Vec::new();
    for (_, built, source) in of.iter().filter(can_be_empty) {
        let newest = source.tables.newest(built.question, written, done);
        let months = not_recorded(r, source, &off, newest).await?;
        can_have.push((built.question.word(), source.item.replace("{off}", &months)));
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
        let asked = Range::default().with_its_start(Period::Month, day);
        let asked = asked.months(day);
        if day == 0 || !runs(r, (table, by.month), asked).await?.is_empty() {
            continue;
        }
        let why = r.uncounted((table, by), asked, state).await?;
        uncounted.extend(why.map(|why| (built.question.word(), why.word())));
    }
    let failed = q.failed(r.rest).await.unwrap_or_default();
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
        let (cause_of_kinds, lacks) = (cause(source, source.kinds, wait), lacks(built.question));
        let has_items = with_items.contains(word) && !of_census;
        let why = match built.question {
            _ if newest.is_none() => {
                let lacks = |table: &str| all(table) && done(table) == 0;
                let failed = failed::of(&failed, lacks, None);
                Some(failed.map_or(MissingWord::NotYet, |_| MissingWord::Failed))
            }
            Question::Cited | Question::Zaps if lacks.is_some() => lacks,
            _ if has_items => None,
            Question::ArrivalSpread => cause_of_kinds.or(lacks),
            _ => lacks.or(cause_of_kinds),
        };
        let now = now(&log, built);
        // The number of a question that cannot be answered is missing with it.
        let no_now = built.headline.filter(|_| now.is_none() && why.is_none());
        let no_now = no_now.and_then(|(name, args)| {
            let word = cause(source, &kinds_of(args), None).or(lacking.get(&name).copied())?;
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
    /// the days or the pairs of the relays do not fit a request, so it reads a part that is enough. `{off}`: the months
    /// that have no number of sightings.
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
                "(SELECT delta FROM bigbrotr.replication WHERE month NOT IN ({off}) LIMIT 1000000) WHERE delta > 0",
            ),
            Question::Authors => of(&authors::TABLES, "bigbrotr.active_authors WHERE n > 0"),
            Question::AuthorVolume => of(&author_volume::TABLES, "bigbrotr.author_volume_month"),
            Question::Cited => Source {
                kinds: Reference::Any.kinds(),
                ..of(&cited::TABLES, "bigbrotr.cited_day WHERE ref = 'any'")
            },
            Question::Delay => of(
                &delay::TABLES,
                "bigbrotr.kind_day WHERE n > 0 AND kind != 1059 AND toYYYYMM(day) NOT IN ({off})",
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
                "(SELECT r1, r2, n FROM bigbrotr.overlap WHERE month NOT IN ({off}) LIMIT 1000000) \
                 WHERE r1 != r2 AND n > 0",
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
            Question::RelayCensus => of(&relay_census::TABLES, "bigbrotr.relay_census_day"),
            Question::OneGroup => by_month(
                &one_group::TABLES,
                "bigbrotr.holder_month WHERE dim = 'cover'",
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

/// The months that the document of the question of `source` leaves out as not recorded, for a list of SQL; a list of no
/// month when there is none.
async fn not_recorded(
    r: Reads<'_>,
    source: &Source,
    off: &[Days],
    newest: u16,
) -> Result<String, ReadError> {
    const EVERY: (u32, u32) = (0, 999_912);
    const NO_MONTH: u32 = 0;
    if !source.item.contains("{off}") {
        return Ok(NO_MONTH.to_string());
    }
    let mut months = first_off(r, off, EVERY, newest).await?;
    let tables = source.tables;
    if let Some(ByRun { month, .. }) = tables.by_run {
        // a run has the events of its month up to its own day
        let runs = runs(r, (tables.needed[0], month), EVERY).await?;
        months.retain(|month, day| *day <= *runs.get(month).unwrap_or(&newest));
    }
    let months = [NO_MONTH].into_iter().chain(months.into_keys());
    let months: Vec<String> = months.map(|month| month.to_string()).collect();
    Ok(months.join(", "))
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
