//! `stats selective-absence`: the events that a relay was expected to hold and does not, by month, relay and kind, from
//! `selective_absence`, and the authors whose events are missing where those of others are kept, from
//! `selective_absence_author`.

use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::doc::{
    AUTHOR_SHARE, AuthorCell, AuthorCellFields, Explanations, Missing, MissingWord, Period,
    Question, RELAY_SHARE, SelectiveAbsence, SelectiveAbsenceDoc, SelectiveAbsenceFields,
    SelectiveAbsenceFormat, SelectiveAbsenceItem, SelectiveAbsenceMeaning, SelectiveAbsenceParams,
    StatedLimit, StatedLimitFields, known_removed, known_share, not_audited,
};
use bigbrotr_core::url::RelayUrl;
use clickhouse::Row as ChRow;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, unrestricted};
use super::events::{of_kinds, one_period};
use super::frame::{Frame, OF_PAIRS, Origin, Reads, Start, Tables, bad, canonical, kept_months};
use super::groups::Sort;
use super::months::{Row, broken, list, not_recorded};
use super::place::{after_relay, urls};
use super::relay::{and_relay, is_collected};
use crate::cost::costed;
use crate::denominator::month_name;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["selective_absence", "selective_absence_author"],
    daily: &[],
    monthly: &[],
    by_run: Some(OF_PAIRS),
    origin: Origin::Sightings,
};
const VIEW: &str = "bb.selective_absence";
const AUTHORS: &str = "bb.selective_absence_author";

/// The cells `a` but those of an author whom a person removed by name: the table holds them until it is built again, and no
/// answer gives them from the start of the removal on (docs/spec/data.md#stays-removed).
const NOT_REMOVED: &str = "concat('\"', lower(hex(a.author)), '\"') NOT IN \
                           (SELECT arg FROM bigbrotr.prune_log WHERE what = 'author')";

/// The cells of a page at most, 330 bytes each as JSON (a start value): a page ends before the item whose cells do not
/// fit, and an item with more is a page of its own, with the cells of the most missing events.
const CELLS: u64 = 1_000;

#[derive(Clone, Debug)]
pub struct SelectiveAbsenceAsk {
    pub range: Range,
    pub relay: Option<RelayUrl>,
    /// Empty: every kind but the restricted ones, which are refused by name: no relay is expected to give one.
    pub kinds: Vec<u16>,
    /// The least missing share of an author that stands out.
    pub author_share: f64,
    /// The share of the relay and kind below which an author stands out.
    pub relay_share: f64,
    pub sort: Sort,
    /// An insert day: refused, as the tables keep only their last state.
    pub as_of: Option<u16>,
}

impl Default for SelectiveAbsenceAsk {
    fn default() -> SelectiveAbsenceAsk {
        SelectiveAbsenceAsk {
            range: Range::default(),
            relay: None,
            kinds: Vec::new(),
            author_share: AUTHOR_SHARE,
            relay_share: RELAY_SHARE,
            sort: Sort::default(),
            as_of: None,
        }
    }
}

/// The expected events of one month, relay and kind.
#[derive(ChRow, Deserialize)]
struct Expected {
    month: u32,
    relay: u32,
    url: String,
    kind: u16,
    expected: u64,
    refused_or_never: u64,
    removed: u64,
    audited: u64,
    /// The insert day of the run that counted the month.
    run: u16,
}

impl Expected {
    fn key(&self) -> Key {
        (self.month, self.relay, self.kind)
    }

    fn removed(&self) -> Option<u64> {
        known_removed(self.expected, self.removed, self.audited)
    }

    fn missing_share(&self) -> Option<f64> {
        known_share(self.expected, self.refused_or_never, self.removed())
    }
}

/// The month, the relay and the kind of an item.
type Key = (u32, u32, u16);

/// The expected events of one author on one relay.
#[derive(ChRow, Deserialize)]
struct Cell {
    month: u32,
    relay: u32,
    kind: u16,
    author: String,
    expected: u64,
    days: u16,
    refused_or_never: u64,
    removed: u64,
    audited: u64,
}

/// The expected events that are missing, the oldest month first or the most expected events, then by relay and kind, with
/// the authors that stand out in each item.
pub async fn selective_absence(
    q: &Query,
    ask: &SelectiveAbsenceAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<SelectiveAbsenceDoc, ReadError> {
    // `authors` holds the public keys of persons, and a removal takes them away: no later reader gets this answer
    costed(q, budget, async {
        ask.range.check()?;
        let kinds = unrestricted(&ask.kinds)?;
        for (name, share) in [
            ("author_share", ask.author_share),
            ("relay_share", ask.relay_share),
        ] {
            if !(0.0..=1.0).contains(&share) {
                return Err(bad(name, "not a share from 0 to 1"));
            }
        }
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        if let Some(url) = &ask.relay {
            filter.relay("relay", url);
        }
        filter.kinds(&kinds);
        filter.sort(ask.sort);
        if ask.sort == Sort::Events {
            one_period(&ask.range, Period::Month)?;
        }
        filter.read("author_share", &ask.author_share, &AUTHOR_SHARE);
        filter.read("relay_share", &ask.relay_share, &RELAY_SHARE);

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let question = Question::SelectiveAbsence;
        let mut frame: Frame<3> = Frame::open(r, question, filter, &TABLES, start).await?;
        let relay = match &ask.relay {
            Some(url) => Some(canonical(r, url).await?.0),
            None => None,
        };
        let of = format!("{}{}", of_kinds(&kinds), and_relay(relay));
        let found = expected(r, &frame, &of, ask.sort).await?;
        if let Some(id) = relay.filter(|_| found.is_empty()) {
            frame.is_collected = is_collected(r, id).await?;
        }
        let standing_out = standing_out(r, ask, &found).await?;
        let fit = fitting(&found, &standing_out);
        let key = |e: &Expected| {
            let first = match ask.sort {
                Sort::Start => e.month.into(),
                Sort::Events => e.expected,
            };
            [first, e.relay.into(), e.kind.into()]
        };
        let (rows, next) = frame.with_unknown(&frame.not_recorded, found, fit, key);

        let counted = rows.iter().filter_map(|row| match row {
            Row::Counted(e) => Some(e),
            Row::Unknown(_) => None,
        });
        let counted: Vec<&Expected> = counted.collect();
        let runs: BTreeMap<u32, u16> = counted.iter().map(|e| (e.month, e.run)).collect();
        let cells = cells(r, ask, &counted, &standing_out).await?;
        let limits = Limits::read(r, &counted).await?;

        let item = |row: Row<Expected>| match row {
            Row::Unknown(month) => Ok(SelectiveAbsenceItem::NotRecorded(not_recorded(month))),
            Row::Counted(e) => {
                let (stated_limit, word) = limits.of(e.relay);
                let (removed, missing_share) = (e.removed(), e.missing_share());
                let words = not_audited(e.expected, removed, missing_share).into_iter();
                let words = words.chain(word.map(|word| ("stated_limit", word)));
                let words = words.map(|(field, word)| (field.to_owned(), word));
                SelectiveAbsence::try_from(SelectiveAbsenceFields {
                    month: month_name(e.month),
                    as_of: date(e.run.into()),
                    missing_share,
                    authors_standing_out: standing_out.get(&e.key()).copied().unwrap_or_default(),
                    relay: e.url,
                    kind: e.kind,
                    expected: e.expected,
                    refused_or_never: e.refused_or_never,
                    removed,
                    audited: e.audited,
                    stated_limit,
                    missing: Missing(words.collect()),
                })
                .map(SelectiveAbsenceItem::Counted)
            }
        };
        let items = rows.into_iter().map(item).collect::<Result<Vec<_>, _>>();
        let items = items.map_err(broken(VIEW))?;
        let mut missing = Missing::default();
        let items = frame.known(q, items, ("items", &kinds), &mut missing)?;
        let cells = items.is_some().then_some(cells);
        if let Some((_, word)) = missing.0.first().filter(|_| cells.is_none()) {
            missing.0.insert(0, ("authors".to_owned(), *word));
        }
        if cells.iter().flatten().any(|cell| cell.removed.is_none()) {
            missing
                .0
                .push(("authors.removed".to_owned(), MissingWord::NotAudited));
        }
        let params = SelectiveAbsenceParams {
            author_share: ask.author_share,
            relay_share: ask.relay_share,
        };
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(q.give(SelectiveAbsenceDoc {
            format: SelectiveAbsenceFormat::V1,
            meaning: SelectiveAbsenceMeaning::Sentence,
            params,
            range: frame.range(),
            authors: list(AUTHORS, cells)?,
            explanations: Explanations,
            items: list(VIEW, items)?,
            missing,
            complete,
            kept: kept_months(frame.kept("selective_absence", &runs)),
            citation: frame.citation_with(&params)?,
            page,
        }))
    })
    .await
}

/// The rows of the page of `frame` that the condition `of` takes, and one more when others follow.
async fn expected(
    r: Reads<'_>,
    frame: &Frame<3>,
    of: &str,
    sort: Sort,
) -> Result<Vec<Expected>, ReadError> {
    let (from, to) = frame.months;
    let (first, order) = match sort {
        Sort::Start => ("t.month", "t.month"),
        Sort::Events => ("t.wanted", "t.wanted DESC"),
    };
    let after = after_relay(r, sort, (first, "t.kind"), frame.key).await?;
    let sql = format!(
        "SELECT t.month AS month, t.relay AS relay, u.url AS url, t.kind AS kind, t.wanted AS expected, \
                t.never AS refused_or_never, t.gone AS removed, t.asked AS audited, t.run AS run \
         FROM (SELECT month, relay, kind, sum(expected) AS wanted, sum(refused_or_never) AS never, sum(removed) AS gone, \
                      sum(audited) AS asked, max(as_of) AS run \
               FROM bigbrotr.selective_absence WHERE month BETWEEN {from} AND {to}{recorded}{of} \
               GROUP BY month, relay, kind) AS t \
         INNER JOIN {urls} AS u ON u.id = t.relay \
         {condition} ORDER BY {order}, u.place, t.kind LIMIT {limit}",
        recorded = frame.recorded("month"),
        urls = urls(),
        condition = after.condition,
        limit = frame.limit + 1,
    );
    r.rows("expected events by relay and kind", &sql, &after.params())
        .await
}

/// The condition of the cells `a` of `items` that pass the thresholds of `ask`; `None` when no item can have one, as its own
/// share is not below `relay_share`. A cell of which nothing is known to be missing, and none was audited, has no share
/// (`known_share`), so it passes none, also an `author_share` of 0.
fn passing<'a>(
    ask: &SelectiveAbsenceAsk,
    items: impl Iterator<Item = &'a Expected>,
) -> Option<String> {
    let is_below = |e: &&Expected| e.missing_share().is_some_and(|s| s < ask.relay_share);
    let of: Vec<String> = items
        .filter(is_below)
        .map(|e| format!("({}, {}, {})", e.month, e.relay, e.kind))
        .collect();
    (!of.is_empty()).then(|| {
        format!(
            "(month, relay, kind) IN ({}) AND (audited > 0 OR refused_or_never > 0) \
             AND (refused_or_never + removed) / expected >= {} AND {NOT_REMOVED}",
            of.join(", "),
            ask.author_share
        )
    })
}

/// The number of the authors that stand out in each of `found` that has one.
async fn standing_out(
    r: Reads<'_>,
    ask: &SelectiveAbsenceAsk,
    found: &[Expected],
) -> Result<HashMap<Key, u64>, ReadError> {
    let Some(passing) = passing(ask, found.iter()) else {
        return Ok(HashMap::new());
    };
    let sql = format!(
        "SELECT month, relay, kind, count() FROM bigbrotr.selective_absence_author AS a WHERE {passing} \
         GROUP BY month, relay, kind"
    );
    let rows: Vec<(u32, u32, u16, u64)> = r.rows("authors that stand out", &sql, &[]).await?;
    let of = rows
        .into_iter()
        .map(|(month, relay, kind, n)| ((month, relay, kind), n));
    Ok(of.collect())
}

/// How many of `found` go into one page by the number of their cells: one at least.
fn fitting(found: &[Expected], standing_out: &HashMap<Key, u64>) -> usize {
    let mut cells = 0;
    let fits = |e: &&Expected| {
        cells += standing_out.get(&e.key()).copied().unwrap_or_default();
        cells <= CELLS
    };
    found.iter().take_while(fits).count().max(1)
}

/// The cells of the items `of`, in their order, the most missing events first.
async fn cells(
    r: Reads<'_>,
    ask: &SelectiveAbsenceAsk,
    of: &[&Expected],
    standing_out: &HashMap<Key, u64>,
) -> Result<Vec<AuthorCell>, ReadError> {
    let with_cells = of.iter().copied();
    let with_cells = with_cells.filter(|e| standing_out.contains_key(&e.key()));
    let Some(passing) = passing(ask, with_cells) else {
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT month, relay, kind, lower(hex(a.author)) AS author, expected, days, refused_or_never, removed, audited \
         FROM bigbrotr.selective_absence_author AS a WHERE {passing} \
         ORDER BY refused_or_never + removed DESC, a.author LIMIT {CELLS} BY month, relay, kind"
    );
    let rows: Vec<Cell> = r.rows("cells of authors", &sql, &[]).await?;
    let mut by_item: HashMap<Key, Vec<Cell>> = HashMap::new();
    for cell in rows {
        let key = (cell.month, cell.relay, cell.kind);
        by_item.entry(key).or_default().push(cell);
    }
    let mut cells = Vec::new();
    for item in of {
        for cell in by_item.remove(&item.key()).unwrap_or_default() {
            let removed = known_removed(cell.expected, cell.removed, cell.audited);
            let fields = AuthorCellFields {
                month: month_name(cell.month),
                relay: item.url.clone(),
                author: cell.author,
                kind: cell.kind,
                expected: cell.expected,
                days: cell.days.into(),
                refused_or_never: cell.refused_or_never,
                removed,
                audited: cell.audited,
                missing_share: known_share(cell.expected, cell.refused_or_never, removed)
                    .unwrap_or_default(),
            };
            cells.push(AuthorCell::try_from(fields).map_err(broken(AUTHORS))?);
        }
    }
    Ok(cells)
}

/// The limits that the relays of a page state in their current NIP-11 documents.
struct Limits {
    /// The census reads the documents: without it none is current.
    is_measured: bool,
    of: HashMap<u32, StatedLimit>,
}

impl Limits {
    async fn read(r: Reads<'_>, items: &[&Expected]) -> Result<Limits, ReadError> {
        let is_measured = r.within(async { Ok(r.q.runs_census().await?) }).await?;
        let mut limits = Limits {
            is_measured,
            of: HashMap::new(),
        };
        if items.is_empty() || !is_measured {
            return Ok(limits);
        }
        let mut relays: Vec<u32> = items.iter().map(|e| e.relay).collect();
        relays.sort_unstable();
        relays.dedup();
        let relays: Vec<String> = relays.iter().map(u32::to_string).collect();
        let sql = format!(
            "SELECT relay, JSONExtractBool(facts, 'limitation', 'payment_required'), \
                    JSONExtractBool(facts, 'limitation', 'restricted_writes'), \
                    JSONExtractUInt(facts, 'limitation', 'min_pow_difficulty') \
             FROM bigbrotr.nip11_facts WHERE relay IN ({})",
            relays.join(", ")
        );
        let rows: Vec<(u32, u8, u8, u64)> = r.rows("limits that relays state", &sql, &[]).await?;
        for (relay, payment, writes, bits) in rows {
            let stated = StatedLimit::try_from(StatedLimitFields {
                payment_required: payment > 0,
                restricted_writes: writes > 0,
                min_pow_difficulty: bits,
            });
            // a document that states none of them is no limit
            limits.of.extend(stated.ok().map(|limit| (relay, limit)));
        }
        Ok(limits)
    }

    /// The limit of a relay, or why it is not known.
    fn of(&self, relay: u32) -> (Option<StatedLimit>, Option<MissingWord>) {
        let word = (!self.is_measured).then_some(MissingWord::NotMeasured);
        (self.of.get(&relay).copied(), word)
    }
}
