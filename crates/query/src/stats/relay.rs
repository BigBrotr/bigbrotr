//! `stats relay`: the statistics of one relay in one object, and the count of the relay list.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    DayEvents, Denominator, KindMonth, Missing, MissingWord, NoParams, Question, RelayMeaning,
    RelayOverlap, SeenOnNoOther, StatsRelayDoc, StatsRelayFormat, YesNoUnknown, share,
};
use bigbrotr_core::shell_word;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::lookup::Relays;

use super::ask::{Filter, Range, month_name};
use super::deletions::within_budget;
use super::frame::{Frame, Reads, Start, Tables, canonical, kept_months, newest, of_months, runs};
use super::overlap::{End, of_not_stored, pairs};
use crate::denominator::month_of;
use crate::error::date;
use crate::{Budget, Query, ReadError, Rest};

const TABLES: Tables = Tables {
    needed: &["relay_day", "relay_kind_month"],
    daily: &["coverage_month"],
    monthly: &["overlap", "relay_span", "seen_only_here"],
    by_run: false,
    sightings: true,
};

#[derive(Clone, Debug)]
pub struct RelayAsk {
    /// Any address of the relay.
    pub url: RelayUrl,
    pub range: Range,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// The statistics of one relay.
pub async fn relay(q: &Query, ask: &RelayAsk, budget: Budget) -> Result<StatsRelayDoc, ReadError> {
    ask.range.check()?;
    let r = Reads::new(q, budget);
    let relay = canonical(r, &ask.url).await?;
    let (id, url) = &relay;
    let mut filter = Filter::default();
    filter.object(url, &shell_word(url));
    filter.range(&ask.range);
    let start = Start::Object(ask.as_of);
    let asked = (filter, &ask.range);
    let mut frame: Frame<0> = Frame::open(r, Question::Relay, asked, &TABLES, start).await?;
    frame.is_collected = is_collected(r, *id).await?;
    let mut missing = Missing::default();

    let (since, word) = match frame.left_out("relay_span") {
        Some(word) => (None, Some(word)),
        None => match since(r, *id).await? {
            None if !frame.is_collected => (None, Some(MissingWord::NotCollected)),
            since => (since, None),
        },
    };
    missing
        .0
        .extend(word.map(|word| ("since".to_owned(), word)));
    let (from, to) = ask.range.days(frame.day);
    let sql = format!(
        "SELECT toUInt16(day), sum(n) AS events FROM bigbrotr.relay_day FINAL WHERE relay = {id} AND ins <= {} \
         AND day BETWEEN toDate({from}) AND toDate({to}){} GROUP BY day HAVING events > 0 ORDER BY day",
        frame.day,
        frame.recorded("toYYYYMM(day)")
    );
    let days: Vec<(u16, u64)> = r.rows("events per day of a relay", &sql, &[]).await?;
    let days = days.into_iter().map(|(day, events)| DayEvents {
        day: date(day.into()),
        events,
    });
    let days = frame.known(q, days.collect(), ("days", &[]), &mut missing);
    let (from, to) = frame.months;
    let sql = format!(
        "SELECT month, kind, sum(n) AS events FROM bigbrotr.relay_kind_month FINAL WHERE relay = {id} \
         AND ins <= {} AND month BETWEEN {from} AND {to}{} \
         GROUP BY month, kind HAVING events > 0 ORDER BY month, kind",
        frame.day,
        frame.recorded("month")
    );
    let kinds: Vec<(u32, u16, u64)> = r.rows("kinds per month of a relay", &sql, &[]).await?;
    let kinds = kinds.into_iter().map(|(month, kind, events)| KindMonth {
        month: month_name(month),
        kind,
        events,
    });
    let kinds = frame.known(q, kinds.collect(), ("kinds", &[]), &mut missing);

    let mut kept = BTreeSet::new();
    let mut denominator = Denominator::None;
    let word = frame.left_out("seen_only_here");
    let seen_on_no_other = if let Some(word) = word {
        missing.0.push(("seen_on_no_other".to_owned(), word));
        None
    } else {
        let rows = no_other(r, *id, &frame).await?;
        let of = rows.iter().map(|row| (row.month, row.as_of)).collect();
        kept.extend(frame.kept("seen_only_here", &of));
        let (items, slot) = with_coverage(r, rows, frame.day).await?;
        denominator = slot;
        frame.known(q, items, ("seen_on_no_other", &[]), &mut missing)
    };
    // the last read, as the direct counts take half of the time that is left
    let word = frame.left_out("overlap");
    let (overlap, word) = within_budget(word, async {
        let mut runs = runs(r, "overlap", frame.months).await?;
        runs.retain(|month, _| !frame.not_recorded.contains(month));
        pairs(r, Some(&relay), &runs, None, End::NONE).await
    })
    .await?;
    missing
        .0
        .extend(word.map(|word| ("overlap".to_owned(), word)));
    let mut not_stored = Vec::new();
    let overlap = overlap.and_then(|(pairs, not_counted)| {
        let of = pairs.iter().map(|p| (p.month, p.as_of)).collect();
        kept.extend(frame.kept("overlap", &of));
        let items = pairs.into_iter().map(|p| RelayOverlap {
            month: month_name(p.month),
            as_of: date(p.as_of.into()),
            jaccard: p.jaccard,
            a_in_b: p.a_in_b,
            b_in_a: p.b_in_a,
            relay: p.b.1,
            shared: p.shared,
            form: p.form,
        });
        not_stored = of_not_stored(not_counted);
        if not_stored.is_empty() {
            frame.known(q, items.collect(), ("overlap", &[]), &mut missing)
        } else {
            Some(items.collect())
        }
    });

    Ok(StatsRelayDoc {
        format: StatsRelayFormat::V1,
        meaning: RelayMeaning::Sentence,
        params: NoParams {},
        relay: url.clone(),
        since,
        days,
        kinds,
        seen_on_no_other,
        arrival_delay: None,
        removals: None,
        overlap,
        not_stored,
        reach: None,
        not_recorded: frame.months_not_recorded(),
        missing,
        complete: frame.complete(),
        kept: kept_months(kept),
        citation: frame.citation(denominator),
        plan: "stats.relay".to_owned(),
    })
}

/// The month of the oldest event that `relay_span` has of a relay.
async fn since(r: Reads<'_>, relay: u32) -> Result<Option<String>, ReadError> {
    let sql = format!(
        "SELECT toUInt16(toDate(toDateTime(least(min(first_ca), 4294967295), 'UTC'))) FROM bigbrotr.relay_span \
         WHERE relay = {relay} HAVING count() > 0"
    );
    let first: Vec<u16> = r.rows("first event of a relay", &sql, &[]).await?;
    Ok(first.first().map(|day| month_name(month_of(*day))))
}

/// The events of one month seen on the relay and on no other.
struct NoOther {
    month: u32,
    /// `yes`, `no`, `unknown`.
    declared: [u64; 3],
    /// The events of the month seen on the relay, up to the insert day of the run.
    seen: u64,
    as_of: u16,
}

async fn no_other(r: Reads<'_>, relay: u32, frame: &Frame<0>) -> Result<Vec<NoOther>, ReadError> {
    let (from, to) = frame.months;
    let sql = format!(
        "WITH alone AS (SELECT month, sumIf(n, declared = 'yes') AS yes, sumIf(n, declared = 'no') AS no, \
                               sumIf(n, declared = 'unknown') AS unknown, max(as_of) AS as_of \
                        FROM bigbrotr.seen_only_here WHERE relay = {relay} AND month BETWEEN {from} AND {to}{} \
                        GROUP BY month) \
         SELECT a.month, a.yes, a.no, a.unknown, sumIf(k.n, k.ins <= a.as_of), a.as_of FROM alone AS a \
         LEFT JOIN (SELECT month, ins, n FROM bigbrotr.relay_kind_month FINAL WHERE relay = {relay}) AS k \
                ON k.month = a.month \
         GROUP BY a.month, a.yes, a.no, a.unknown, a.as_of ORDER BY a.month",
        frame.recorded("month")
    );
    let rows: Vec<(u32, u64, u64, u64, u64, u16)> =
        r.rows("events on no other relay", &sql, &[]).await?;
    let row = |(month, yes, no, unknown, seen, as_of)| NoOther {
        month,
        declared: [yes, no, unknown],
        seen,
        as_of,
    };
    Ok(rows.into_iter().map(row).collect())
}

/// `rows` with the denominators of each month, and those of the last one for the `cite` line.
async fn with_coverage(
    r: Reads<'_>,
    rows: Vec<NoOther>,
    day: u16,
) -> Result<(Vec<SeenOnNoOther>, Denominator<'static>), ReadError> {
    let last = rows.last().map(|row| row.month);
    let months = rows.iter().map(|row| row.month).collect();
    let (coverage, slot) = of_months(r, months, last, day).await?;
    let items = rows.into_iter().filter_map(|row| {
        let month = month_name(row.month);
        let of = coverage.iter().find(|c| c.month == month);
        let [yes, no, unknown] = row.declared;
        let events = yes + no + unknown;
        Some(SeenOnNoOther {
            month,
            as_of: date(row.as_of.into()),
            events,
            // an import that was removed since the run leaves fewer events than the run counted
            share: share(events, row.seen.max(events))?,
            declared: YesNoUnknown { yes, no, unknown },
            relays_covered: of.map(|c| c.relays_covered),
            relays_collected: of.map(|c| c.relays_collected),
            weighted_share: of.and_then(|c| c.weighted_share),
            low_coverage: of.map(|c| c.low_coverage),
        })
    });
    Ok((items.collect(), slot))
}

/// The canonical relays of the registry, each with whether collect reads it now.
async fn known_relays(r: Reads<'_>, relay: Option<u32>) -> Result<Vec<(u32, bool)>, ReadError> {
    let one = relay.map_or(String::new(), |id| format!(" AND relay_id = {id}"));
    let sql = format!(
        "SELECT relay_id, url, toBool(ifNull(state = 'active', false)) FROM bb.relay \
         WHERE url = relay AND network != 'import'{one}"
    );
    let known: Vec<(u32, String, bool)> = r.rows("relays of the registry", &sql, &[]).await?;
    let collect = &r.q.collect;
    let is_collected = |url: &str, is_active: bool| {
        let is_listed = match &collect.relays {
            Relays::Discovered => true,
            Relays::List(list) => list.iter().any(|u| u.as_str() == url),
        };
        collect.runs && is_active && is_listed
    };
    let relay = |(id, url, is_active): (u32, String, bool)| (id, is_collected(&url, is_active));
    Ok(known.into_iter().map(relay).collect())
}

/// Whether collect reads the relay now.
pub(super) async fn is_collected(r: Reads<'_>, relay: u32) -> Result<bool, ReadError> {
    let known = known_relays(r, Some(relay)).await?;
    Ok(known.iter().any(|(_, is_collected)| *is_collected))
}

/// The events of the last 30 days, by `created_at`, on each relay of the relay list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Events30d {
    /// By the registry number of the canonical relay, or why there is no count: `not_collected` when collect does not
    /// read the relay, `not_recorded` when one of the months of the 30 days is not recorded.
    pub of: BTreeMap<u32, Result<u64, MissingWord>>,
    /// The last insert day of the counts, days since 1970-01-01, and the last of the 30 days.
    pub as_of: u16,
}

impl Events30d {
    /// What the numbers are: a relay can hold more than this installation could read there.
    pub const LABEL: &str = "seen by this installation";
}

/// The events of the last 30 days that this installation saw on each known relay.
pub async fn events_30d(q: &Query, rest: Rest) -> Result<Events30d, ReadError> {
    const DAYS: u16 = 30;
    const TABLE: &str = "relay_day";
    let r = Reads { q, rest };
    let (as_of, is_recorded) = newest(r, TABLE, DAYS).await?;
    let sql = format!(
        "SELECT relay, sum(n) FROM bigbrotr.{TABLE} FINAL WHERE ins <= {as_of} \
         AND day BETWEEN toDate({}) AND toDate({as_of}) GROUP BY relay",
        as_of.saturating_sub(DAYS - 1)
    );
    let counts: Vec<(u32, u64)> = r.rows("events of 30 days per relay", &sql, &[]).await?;
    let counts: BTreeMap<u32, u64> = counts.into_iter().collect();
    let known = known_relays(r, None).await?;
    let count = |(id, is_collected): (u32, bool)| {
        let events = counts.get(&id).copied().unwrap_or_default();
        let events = match (is_collected, is_recorded) {
            (false, _) => Err(MissingWord::NotCollected),
            (true, false) => Err(MissingWord::NotRecorded),
            (true, true) => Ok(events),
        };
        (id, events)
    };
    Ok(Events30d {
        of: known.into_iter().map(count).collect(),
        as_of,
    })
}
