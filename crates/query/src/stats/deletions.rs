//! `stats deletions`: the deletion (NIP-09) and vanish (NIP-62) requests of each month, from `kind_day`, their targets of
//! the same author, from `deletion`, and the current events that they mark, from `current`.

use bigbrotr_core::doc::{
    Compare, CompareParams, Cost, Deletions, DeletionsDoc, DeletionsFormat, DeletionsMeaning,
    DeletionsThen, Denominator, Marked, Missing, MissingWord, Period, Question, StatsPage, Targets,
};
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::num::float;
use bigbrotr_store::pg::rows::marked_day::Locator;

use super::ask::{Filter, Paging, Range};
use super::compare::{Comparison, Value, covered};
use super::events::{PerGroup, Which, of_kinds, others, others_of, per_group};
use super::frame::{Frame, Origin, Reads, Start, Tables, of_months};
use super::groups::Sort;
use crate::cost::costed;
use crate::denominator::{month_name, month_of};
use crate::presence::{DELETION, Periods, VANISH};
use crate::{Budget, Query, ReadError};

/// The kinds of the requests.
pub(super) const KINDS: [u16; 2] = [DELETION, VANISH];

pub(super) const TABLES: Tables = Tables {
    needed: &["kind_day"],
    daily: &["deletion", "current"],
    monthly: &[],
    by_run: None,
    origin: Origin::Record,
};

/// With `compare` the answer has the coverage of its months.
const COMPARED: Tables = Tables {
    daily: &["deletion", "current", "coverage_month", "relay_day"],
    ..TABLES
};

#[derive(Clone, Debug, Default)]
pub struct DeletionsAsk {
    pub range: Range,
    pub compare: Option<Compare>,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// The requests of each month, the oldest first, and what all requests ask for.
pub async fn deletions(
    q: &Query,
    ask: &DeletionsAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<DeletionsDoc, ReadError> {
    costed(q, budget, async {
        ask.range.check()?;
        let mut filter = Filter::default();
        filter.range(&ask.range);
        filter.compare(ask.compare);
        let comparison = Comparison::of(ask.compare, Period::Month);
        let tables = comparison.map_or(&TABLES, |_| &COMPARED);

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let asked = (filter, &ask.range);
        let frame: Frame<2> = Frame::open(r, Question::Deletions, asked, tables, start).await?;
        let days = ask.range.days(frame.day);
        let which = Which::Page(frame.key, frame.limit + 1);
        let month = "toStartOfMonth(day)";
        let of = ("kind", &*of_kinds(&KINDS));
        let mut found = per_group(r, (month, days), of, frame.day, (which, Sort::Start)).await?;
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|e| frame.next([e.start.into(), e.group.into()]));

        let keys = others_of(comparison, &found);
        let others = others(r, &keys, month, of, frame.day).await?;
        let starts = found
            .iter()
            .map(|e| e.start)
            .filter(|_| comparison.is_some());
        let starts = starts.chain(keys.iter().map(|(start, _)| *start));
        let coverage = of_months(r, starts.map(month_of).collect(), None, frame.day).await?;

        let mut missing = Missing::default();
        missing.0.extend(coverage.missing("coverage"));
        let periods = Periods::sql();
        let periods = r.rows("levels of the periods", &periods, &[]).await?;
        let periods = q.periods_of(periods).await?;
        let unknown = KINDS.iter().find(|k| !q.has_requests(**k, &periods));
        let unknown = unknown.map(|k| q.not_known(*k));
        let (of_deletion, of_current) = (frame.left_out("deletion"), frame.left_out("current"));
        let (no_targets, no_marked) = (
            unknown.or(of_deletion),
            unknown.or(of_deletion).or(of_current),
        );
        let targets = within_budget(no_targets, targets(r)).await;
        let marked = within_budget(no_marked, marked(r)).await;
        let mut part = |field: &str, word: Option<MissingWord>| {
            missing.0.extend(word.map(|word| (field.to_owned(), word)));
        };
        let ((targets, no_targets), (marked, no_marked)) = (targets?, marked?);
        part("targets", no_targets);
        part("marked", no_marked);

        let value = |e: &PerGroup| Value {
            of: float(e.events),
            as_of: frame.day,
        };
        let then = others.iter().map(|e| {
            let then = DeletionsThen {
                month: month_name(month_of(e.start)),
                requests: e.events,
            };
            ((e.start, e.group), (value(e), then))
        });
        let then = then.collect();
        let items = found.iter().map(|e| Deletions {
            month: month_name(month_of(e.start)),
            kind: e.group,
            requests: e.events,
            against: comparison.map(|c| {
                let covered = |start| covered(&coverage.months, start);
                c.against(((e.start, e.group), value(e)), &then, covered)
            }),
        });
        Ok(DeletionsDoc {
            format: DeletionsFormat::V1,
            meaning: DeletionsMeaning::Sentence,
            params: CompareParams {
                compare: ask.compare,
            },
            targets: targets.flatten(),
            marked: marked.flatten(),
            items: frame.known(q, items.collect(), ("items", &KINDS), &mut missing),
            coverage: comparison.map(|_| coverage.months),
            missing,
            complete: frame.complete(),
            citation: frame.citation(Denominator::None),
            page: StatsPage {
                next,
                plan: "stats.deletions".to_owned(),
                cost: Cost::default(),
            },
        })
    })
    .await
}

/// What `count` gives, or no value with its word: `word` when there is one, `over_budget` when the count does not fit
/// what is left of the budget.
pub(super) async fn within_budget<T>(
    word: Option<MissingWord>,
    count: impl Future<Output = Result<T, ReadError>>,
) -> Result<(Option<T>, Option<MissingWord>), ReadError> {
    if word.is_some() {
        return Ok((None, word));
    }
    match count.await {
        Err(ReadError::QueryTooBroad { .. }) => Ok((None, Some(MissingWord::OverBudget))),
        count => count.map(|n| (Some(n), None)),
    }
}

/// The kinds that these numbers leave out: they go to everybody, beside the public requests that name an id or an author.
fn restricted() -> String {
    RESTRICTED.map(|kind| kind.0.to_string()).join(", ")
}

/// The distinct targets of the requests' own authors. An event of a restricted kind counts as one that is not stored. An
/// `e` target is found by the first 8 bytes of its id, as
/// `id_index` holds them: an id that shares them with a stored event of another author counts as that event. `None` while
/// `id_index` can lack rows, when a stored target would count as not stored.
async fn targets(r: Reads<'_>) -> Result<Option<Targets>, ReadError> {
    let sql = format!(
        "\
        WITH \
          asked AS (SELECT DISTINCT target, author, toFixedString(substring(target, 1, 8), 8) AS id8 \
                    FROM bigbrotr.deletion WHERE tk = 'e'), \
          found AS (SELECT DISTINCT id8, kind, created_at, pk4 FROM bigbrotr.id_index \
                    WHERE id8 IN (SELECT id8 FROM asked) AND kind NOT IN ({})) \
        SELECT 'id', uniqExact(id) FROM bigbrotr.events WHERE (kind, pubkey, created_at, id) IN (\
            SELECT f.kind, a.author, f.created_at, toFixedString(a.target, 32) FROM asked AS a \
            INNER JOIN found AS f ON f.id8 = a.id8 WHERE f.pk4 = toFixedString(substring(a.author, 1, 4), 4)) \
        UNION ALL SELECT 'id_not_stored', uniqExact(target) FROM asked WHERE id8 NOT IN (SELECT id8 FROM found) \
        UNION ALL SELECT 'coordinate', uniqExact(target) FROM bigbrotr.deletion \
            WHERE tk = 'a' AND splitByChar(':', target)[2] = lower(hex(author)) \
        UNION ALL SELECT 'vanish', uniqExact(target) FROM bigbrotr.deletion WHERE tk = 'v'",
        restricted()
    );
    let before = r.q.look(Locator::IdIndex).await?;
    let found: Vec<(String, u64)> = r.rows("targets of the requests", &sql, &[]).await?;
    if before
        .proves_miss(&r.q.look(Locator::IdIndex).await?)
        .is_err()
    {
        return Ok(None);
    }
    let of = |name: &str| found.iter().find(|(n, _)| n == name).map_or(0, |(_, n)| *n);
    Ok(Some(Targets {
        id: of("id"),
        id_not_stored: of("id_not_stored"),
        coordinate: of("coordinate"),
        vanish: of("vanish"),
    }))
}

/// The current winners that a request marks, by the rules of `bb.event` (docs/spec/data.md#current-state).
async fn marked(r: Reads<'_>) -> Result<Option<Marked>, ReadError> {
    let sql = format!(
        "\
        WITH winners AS (\
          SELECT pubkey, concat(toString(kind), ':', lower(hex(pubkey)), ':', d) AS coordinate, max(w) AS winner, \
                 winner.1 AS at, substring(bitNot(winner.2), 1, 32) AS id \
          FROM bigbrotr.current WHERE kind NOT IN ({}) GROUP BY kind, pubkey, d) \
        SELECT countIf((w.id, w.pubkey) IN (SELECT target, author FROM bigbrotr.deletion WHERE tk = 'e')), \
               countIf(a.is_asked AND a.last >= w.at), countIf(v.is_asked AND v.last >= w.at) \
        FROM winners AS w \
        LEFT JOIN (SELECT target, author, max(del_ca) AS last, true AS is_asked FROM bigbrotr.deletion \
                   WHERE tk = 'a' GROUP BY target, author) AS a ON a.target = w.coordinate AND a.author = w.pubkey \
        LEFT JOIN (SELECT author, max(del_ca) AS last, true AS is_asked FROM bigbrotr.deletion \
                   WHERE tk = 'v' AND scope = '' GROUP BY author) AS v ON v.author = w.pubkey",
        restricted()
    );
    let found: Vec<(u64, u64, u64)> = r.rows("current events marked", &sql, &[]).await?;
    Ok(found.first().map(|(by_id, by_coordinate, vanish)| Marked {
        deletion_requested_by_id: *by_id,
        deletion_requested_by_coordinate: *by_coordinate,
        vanish_requested: *vanish,
    }))
}
