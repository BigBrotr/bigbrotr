//! `stats spot-checks`: what each relay did in a month when a spot check asked it for an id by id, from `id_checks`. The
//! ids that a relay announced and those that it said not to have are two shares, never one.

use bigbrotr_core::doc::{
    AnnouncedAnswers, ClaimedAbsentAnswers, Cost, MIN_ANSWERS, Missing, Question, SpotChecks,
    SpotChecksDoc, SpotChecksDocFields, SpotChecksFormat, SpotChecksMeaning, SpotChecksParams,
    StatsPage,
};
use bigbrotr_core::url::RelayUrl;
use clickhouse::Row;
use schemars::JsonSchema;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range};
use super::frame::{Frame, Origin, Reads, Start, Tables, canonical};
use super::months::{broken, list};
use super::place::{ADDRESSES, Place, of_relays, place_of, urls};
use super::relay::is_collected;
use crate::cost::answered;
use crate::denominator::month_name;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["id_checks"],
    daily: &[],
    monthly: &[],
    by_run: None,
    origin: Origin::Record,
};
const VIEW: &str = "bb.id_checks";

/// The order of the items of a page. A share that is null comes last, and two items with one share are in the order of
/// their relays, then of their months.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpotCheckSort {
    /// The largest share of announced ids that the relay did not serve first.
    #[default]
    NotServedShare,
    /// The largest share of ids said to be absent that the relay served first.
    ServedShare,
    /// By relay.
    Relay,
}

#[derive(Clone, Debug)]
pub struct SpotChecksAsk {
    /// Of the months in which the ids were asked.
    pub range: Range,
    pub relay: Option<RelayUrl>,
    /// A share of fewer classified answers is null.
    pub min_answers: u64,
    pub sort: SpotCheckSort,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

impl Default for SpotChecksAsk {
    fn default() -> SpotChecksAsk {
        SpotChecksAsk {
            range: Range::default(),
            relay: None,
            min_answers: MIN_ANSWERS,
            sort: SpotCheckSort::default(),
            as_of: None,
        }
    }
}

/// The answers of a relay in a month: `served`, `not_served` and `not_checkable` of the two groups of claims.
#[derive(Row, Deserialize)]
struct Answers {
    relay: u32,
    url: String,
    month: u32,
    announced: (u64, u64, u64),
    claimed_absent: (u64, u64, u64),
    /// The share of the sort as a number of the same order; 0 for none.
    rank: u64,
}

/// The answers to the id checks by relay and month, in the order of `ask.sort`.
pub async fn spot_checks(
    q: &Query,
    ask: &SpotChecksAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<SpotChecksDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let mut filter = Filter::default();
        filter.range(&ask.range);
        if let Some(url) = &ask.relay {
            filter.relay("relay", url);
        }
        filter.read("min_answers", &ask.min_answers, &MIN_ANSWERS);
        let sort = match ask.sort {
            SpotCheckSort::NotServedShare => None,
            SpotCheckSort::ServedShare => Some("served_share"),
            SpotCheckSort::Relay => Some("relay"),
        };
        if let Some(sort) = sort {
            filter.word(format!("sort {sort}"));
            filter.arg("--sort", sort);
        }

        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let asked = (filter, &ask.range);
        let mut frame: Frame<3> =
            Frame::open(r, Question::SpotChecks, asked, &TABLES, start).await?;
        let relay = match &ask.relay {
            Some(url) => Some(canonical(r, url).await?.0),
            None => None,
        };
        let mut found = answers(r, ask, relay, &frame).await?;
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|a| frame.next([a.rank, a.relay.into(), a.month.into()]));
        if let Some(id) = relay.filter(|_| found.is_empty()) {
            frame.is_collected = is_collected(r, id).await?;
        }

        let min = ask.min_answers;
        let item = |a: Answers| {
            let ((s, n, u), (cs, cn, cu)) = (a.announced, a.claimed_absent);
            SpotChecks {
                relay: a.url,
                month: month_name(a.month),
                announced: AnnouncedAnswers::new(s, n, u, min),
                claimed_absent: ClaimedAbsentAnswers::new(cs, cn, cu, min),
            }
        };
        let items = found.into_iter().map(item).collect();
        let mut missing = Missing::default();
        let items = frame.known(q, items, ("items", &[]), &mut missing);
        let params = SpotChecksParams { min_answers: min };
        let doc = SpotChecksDoc::try_from(SpotChecksDocFields {
            format: SpotChecksFormat::V1,
            meaning: SpotChecksMeaning::Sentence,
            params,
            items: list(VIEW, items)?,
            missing,
            complete: frame.complete(),
            citation: frame.citation_with(&params)?,
            page: StatsPage {
                next,
                plan: "stats.spot_checks".to_owned(),
                cost: Cost::default(),
            },
        });
        Ok(q.give(doc.map_err(broken(VIEW))?))
    })
    .await
}

/// The answers of the page of `frame`, and one more when others follow. The ids of a deletion request are of another
/// question (`deletion-compliance`).
async fn answers(
    r: Reads<'_>,
    ask: &SpotChecksAsk,
    relay: Option<u32>,
    frame: &Frame<3>,
) -> Result<Vec<Answers>, ReadError> {
    let (from, to) = frame.months;
    // the bits of two shares, which are 0 or more, have the order of the shares
    let share = |of: &str, part: &str| {
        let classified = format!("{of}.1 + {of}.2");
        let min = ask.min_answers.max(1);
        format!("if({classified} < {min}, 0, reinterpretAsUInt64({part} / ({classified})) + 1)")
    };
    let rank = match ask.sort {
        SpotCheckSort::NotServedShare => share("announced", "announced.2"),
        SpotCheckSort::ServedShare => share("claimed_absent", "claimed_absent.1"),
        SpotCheckSort::Relay => "toUInt64(0)".to_owned(),
    };
    let one = relay.map_or_else(String::new, |id| of_relays([id]));
    let (after, (text, number)): (String, Place) = match frame.key {
        Some([rank, relay, month]) => (
            format!(
                "WHERE rank < {rank} OR rank = {rank} \
                   AND (u.place, t.month) > (({{text:String}}, {{number:UInt32}}), {month})"
            ),
            place_of(r, relay).await?,
        ),
        None => (String::new(), Place::default()),
    };
    let sql = format!(
        "SELECT t.canonical AS relay, u.url AS url, t.month AS month, t.announced AS announced, \
                t.claimed_absent AS claimed_absent, {rank} AS rank \
         FROM (SELECT a.canonical AS canonical, c.month AS month, \
                      (sum(c.told.1), sum(c.told.2), sum(c.told.3)) AS announced, \
                      (sum(c.denied.1), sum(c.denied.2), sum(c.denied.3)) AS claimed_absent \
               FROM (SELECT relay, month, \
                            (sumIf(served, claim = 'announced'), sumIf(not_served, claim = 'announced'), \
                             sumIf(not_checkable, claim = 'announced')) AS told, \
                            (sumIf(served, claim != 'announced'), sumIf(not_served, claim != 'announced'), \
                             sumIf(not_checkable, claim != 'announced')) AS denied \
                     FROM bigbrotr.id_checks FINAL \
                     WHERE ins <= {cut} AND month BETWEEN {from} AND {to} AND claim != 'deleted_target'{one} \
                     GROUP BY relay, month) AS c \
               INNER JOIN {ADDRESSES} AS a ON a.id = c.relay GROUP BY a.canonical, c.month) AS t \
         INNER JOIN {urls} AS u ON u.id = t.canonical {after} \
         ORDER BY rank DESC, u.place, t.month LIMIT {limit}",
        cut = frame.day,
        urls = urls(),
        limit = frame.limit + 1,
    );
    let number = number.to_string();
    let params: &[(&str, &str)] = &[("text", &text), ("number", &number)];
    let params = if frame.key.is_some() { params } else { &[] };
    r.rows("answers to id checks", &sql, params).await
}
