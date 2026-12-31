//! `stats relay`: the statistics of one relay in one object.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    ArrivalDelay, Cost, DayEvents, Denominator, GoneByCause, KindMonth, Missing, MissingWord,
    MonthCoverage, NoParams, Period, Question, RelayMeaning, RelayOverlap, Removals, SeenOnNoOther,
    StatsRelayDoc, StatsRelayFormat, YesNoUnknown, share,
};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::periods::{Of, PeriodRow, Periods};

use super::ask::{Filter, Range, first_day, next_month};
use super::collection::RELAY_LIST;
use super::deletions::KINDS as REQUESTS;
use super::frame::{
    Frame, Origin, PageCoverage, Reads, Start, Tables, canonical, kept_months, of_months, runs,
};
use super::overlap::{End, Which, of_not_stored, pairs};
use super::relay_reach;
use crate::cost::answered;
use crate::denominator::{month_name, month_of};
use crate::error::date;
use crate::{Budget, Query, ReadError};

/// The table of the removals.
const REMOVALS: &str = "relay_removal_month";

pub(super) const TABLES: Tables = Tables {
    needed: &["relay_day", "relay_kind_month"],
    daily: &["coverage_month", "relay_lag", REMOVALS],
    monthly: &["overlap", "relay_span", "seen_only_here"],
    by_run: None,
    origin: Origin::Sightings,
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
    answered(q, ask, budget, async {
    ask.range.check()?;
    let r = Reads::new(q, budget);
    let relay = canonical(r, &ask.url).await?;
    let (id, url) = &relay;
    let mut filter = Filter::new(Period::Month);
    // the canonical relay of an open URL can have a secret path
    let shown = q.shown(url);
    filter.object(&shown);
    filter.range(&ask.range);
    let start = Start::Object(ask.as_of);
    let mut frame: Frame<0> = Frame::open(r, Question::Relay, filter, &TABLES, start).await?;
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
    // a day of the last ones: twelve months of days are no list to read
    let days = ask.range.with_its_start(Period::Day, frame.day);
    let (from, to) = days.days(frame.day);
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
    let days = frame.known(q, days.collect(), ("days", &[]), &mut missing)?;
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
    let kinds = frame.known(q, kinds.collect(), ("kinds", &[]), &mut missing)?;

    let mut kept = BTreeSet::new();
    let mut denominator = Denominator::None;
    let word = frame.left_out("seen_only_here");
    let seen_on_no_other = if let Some(word) = word {
        missing.0.push(("seen_on_no_other".to_owned(), word));
        None
    } else {
        let mut runs = runs(r, ("seen_only_here", "month"), frame.months).await?;
        runs.retain(|month, _| !frame.not_recorded.contains(month));
        let mut rows = no_other(r, Some(*id), &runs).await?;
        rows.retain(|row| row.events() > 0);
        let of = rows.iter().map(|row| (row.month, row.as_of)).collect();
        kept.extend(frame.kept("seen_only_here", &of));
        let table = ("seen_only_here", !runs.is_empty());
        let (items, coverage) = with_coverage(r, rows, frame.day).await?;
        denominator = coverage.slot;
        missing.0.extend(coverage.missing("seen_on_no_other"));
        let field = "seen_on_no_other";
        frame.known_of_months(r, table, items, field, &mut missing).await?
    };
    let mut periods = None;
    let arrival_delay = match frame.not_yet("relay_lag") {
        Some(word) => {
            missing.0.push(("arrival_delay".to_owned(), word));
            None
        }
        None => {
            let (buckets, levels) = delays(r, *id, &frame).await?;
            let known = frame.known(q, buckets, ("arrival_delay", &[]), &mut missing)?;
            // a copy counts by the relay list of its author, so while the lists have no tags none is found
            let lists = levels.known(&q.kinds, RELAY_LIST, Of::Table("write_relay_span"));
            periods = Some(levels);
            match lists {
                Err(word) if known.as_ref().is_some_and(Vec::is_empty) => {
                    missing.0.push(("arrival_delay".to_owned(), word));
                    None
                }
                _ => known,
            }
        }
    };
    let removals = match frame.not_yet(REMOVALS) {
        Some(word) => {
            missing.0.push(("removals".to_owned(), word));
            None
        }
        None => {
            let recorded = frame.recorded("month");
            let rows = (frame.day, &*recorded);
            let (found, word) = removed(r, Some(*id), frame.months, rows, periods.as_ref()).await?;
            missing.0.extend(word.map(|word| ("removals.deleted".to_owned(), word)));
            let months = found.into_iter().map(|(_, removals)| removals).collect();
            let known = frame.known(q, months, ("removals", &[]), &mut missing)?;
            if known.as_ref().is_some_and(Vec::is_empty) {
                // no audit and no `gone` row in these months
                let word = MissingWord::NotAudited;
                missing.0.push(("removals".to_owned(), word));
                None
            } else {
                known
            }
        }
    };
    // after the reads of the tables, as the direct counts take half of the time that is left
    let word = frame.left_out("overlap");
    let overlap = async |rest| {
        let r = Reads { rest, ..r };
        let mut runs = runs(r, ("overlap", "month"), frame.months).await?;
        runs.retain(|month, _| !frame.not_recorded.contains(month));
        let found = pairs(r, (Some(&relay), Which::default()), &runs, None, End::NONE).await?;
        Ok::<_, ReadError>((found, !runs.is_empty()))
    };
    let (overlap, word) = of_extra(match word {
        Some(word) => Err(word),
        None => r.rest.extra(overlap).await?,
    });
    missing
        .0
        .extend(word.map(|word| ("overlap".to_owned(), word)));
    let mut not_stored = Vec::new();
    let overlap = if let Some(((pairs, not_counted), is_counted)) = overlap {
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
            let table = ("overlap", is_counted);
            let items = items.collect();
            frame.known_of_months(r, table, items, "overlap", &mut missing).await?
        } else {
            Some(items.collect())
        }
    } else {
        None
    };

    // the days of the census are not insert days: its window ends at its own last day
    let word = (frame.day != frame.newest).then_some(MissingWord::NotKeptPerInsertDay);
    let reach = async |rest| Box::pin(relay_reach::of_relay(Reads { rest, ..r }, *id)).await;
    let (reach, word) = of_extra(match word {
        Some(word) => Err(word),
        None => r.rest.extra(reach).await?,
    });
    let (reach, word) = match reach {
        Some(Ok(reach)) => (Some(reach), word),
        Some(Err(why)) => (None, Some(why)),
        None => (None, word),
    };
    missing
        .0
        .extend(word.map(|word| ("reach".to_owned(), word)));

    let complete = frame.complete(&mut missing);
    let links = frame.links();
    Ok(q.give(StatsRelayDoc {
        format: StatsRelayFormat::V1,
        meaning: RelayMeaning::Sentence,
        params: NoParams {},
        range: frame.range(),
        relay: url.clone(),
        since,
        days,
        kinds,
        seen_on_no_other,
        arrival_delay,
        removals,
        overlap,
        not_stored,
        reach,
        not_recorded: frame.months_not_recorded(),
        missing,
        complete,
        kept: kept_months(kept),
        citation: frame.citation(denominator),
        plan: "stats.relay".to_owned(),
        cost: Cost::default(),
        links,
    }))
    })
    .await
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

/// The buckets of the arrival delay of the copies on a relay, by the month of the events, the oldest first, and the levels
/// of the periods, which come with the same statement.
async fn delays(
    r: Reads<'_>,
    relay: u32,
    frame: &Frame<0>,
) -> Result<(Vec<ArrivalDelay>, Periods), ReadError> {
    let (from, to) = frame.months;
    let sql = format!(
        "SELECT 'delay', '', toUInt64(month), toUInt64(b), sum(n) AS events FROM bigbrotr.relay_lag FINAL \
         WHERE relay = {relay} AND ins <= {} AND month BETWEEN {from} AND {to}{} GROUP BY month, b HAVING events > 0 \
         UNION ALL {}",
        frame.day,
        frame.recorded("month"),
        Periods::SQL
    );
    let what = "arrival delay on a relay, and levels of the periods";
    let rows: Vec<PeriodRow> = r.rows(what, &sql, &[]).await?;
    let (mut delays, rows): (Vec<_>, Vec<_>) =
        (rows.into_iter()).partition(|(source, ..)| source == "delay");
    delays.sort_by_key(|(_, _, month, b, _)| (*month, *b));
    let bucket = |(_, _, month, b, events): PeriodRow| {
        // the bucket `b` ends at 2^b ms, and starts where the one before it ends: the first one at 0
        let to_ms = u32::try_from(b).ok().and_then(|b| 1_u64.checked_shl(b));
        let to_ms = to_ms.unwrap_or(u64::MAX);
        ArrivalDelay {
            month: month_name(u32::try_from(month).unwrap_or(u32::MAX)),
            from_ms: to_ms / 2,
            to_ms,
            events,
        }
    };
    let delays = delays.into_iter().map(bucket).collect();
    Ok((delays, r.q.periods_of(rows).await?))
}

/// What the audits of each month from `from` to `to` found gone and back on the relay `relay`, or on each relay, by
/// relay and month, up to the insert day `day`; `and` is one more condition on the rows. `audited` counts the ids of
/// one pass over each month of `created_at`, and the share is of these months alone
/// (docs/spec/statistics.md#relay-removal-month). Beside it why some month has
/// no number of `deleted`. The levels that say so come with the same statement where the caller has no `periods`.
pub(super) async fn removed(
    r: Reads<'_>,
    relay: Option<u32>,
    (from, to): (u32, u32),
    (day, and): (u16, &str),
    periods: Option<&Periods>,
) -> Result<(Vec<(u32, Removals)>, Option<MissingWord>), ReadError> {
    let levels = periods.map_or_else(|| format!(" UNION ALL {}", Periods::SQL), |_| String::new());
    let sql = format!(
        "SELECT 'month', arrayStringConcat([sum(a), sum(b), sum(c), sum(d), sum(e), sum(f), sum(pass), sumIf(e, pass > 0)], ' '), \
                toUInt64(relay), toUInt64(month), toUInt64(0) \
         FROM (SELECT relay, month, w_month, sum(retention) AS a, sum(superseded) AS b, sum(deleted) AS c, \
                      sum(expired) AS d, sum(unexplained) AS e, sum(back) AS f, max(audited) AS pass \
               FROM bigbrotr.relay_removal_month FINAL WHERE ins <= {day} AND month BETWEEN {from} AND {to}{}{and} \
               GROUP BY relay, month, w_month) \
         GROUP BY relay, month{levels}",
        and_relay(relay)
    );
    let what = "removals by relay and month, and levels of the periods";
    let rows: Vec<PeriodRow> = r.rows(what, &sql, &[]).await?;
    let (mut months, rows): (Vec<_>, Vec<_>) =
        (rows.into_iter()).partition(|(source, ..)| source == "month");
    if months.is_empty() {
        return Ok((Vec::new(), None));
    }
    months.sort_by_key(|(_, _, relay, month, _)| (*relay, *month));
    let read;
    let periods = match periods {
        Some(periods) => periods,
        None => {
            read = r.q.periods_of(rows).await?;
            &read
        }
    };
    let mut lacks: BTreeMap<u32, Option<MissingWord>> = BTreeMap::new();
    let mut word = None;
    let mut removals = Vec::new();
    for (_, counts, relay, month, _) in months {
        let number = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
        let (relay, month) = (number(relay), number(month));
        let mut counts = counts.split(' ').map(|n| n.parse().unwrap_or(0));
        let mut next = || counts.next().unwrap_or(0);
        let mut gone = GoneByCause {
            retention: next(),
            superseded: next(),
            deleted: Some(next()),
            expired: next(),
            unexplained: next(),
        };
        let (back, audited) = (next(), (next(), next()));
        if gone.can_be_deleted() {
            let of = lacks.entry(month);
            let lacks = of.or_insert_with(|| without_requests(r.q, periods, month, day));
            gone.deleted = gone.deleted.filter(|_| lacks.is_none());
            word = word.or(*lacks);
        }
        removals.push((
            relay,
            Removals::new(month_name(month), &gone, back, audited),
        ));
    }
    Ok((removals, word))
}

/// Why the removals that the audits of `month` found up to the insert day `day` have no number of `deleted`: the job
/// classes those of a day by the requests that the record has then (docs/spec/statistics.md#removal-causes).
fn without_requests(q: &Query, periods: &Periods, month: u32, day: u16) -> Option<MissingWord> {
    let last = first_day(next_month(month)).saturating_sub(1).min(day);
    let mut days = first_day(month)..=last;
    days.find_map(|day| {
        let mut kinds = REQUESTS.iter();
        kinds.find_map(|kind| {
            let known = periods.known_by_requests(&q.kinds, *kind, day, REMOVALS);
            known.err()
        })
    })
}

/// The events of one month on one relay.
pub(super) struct NoOther {
    pub(super) relay: u32,
    month: u32,
    /// Those seen on no other relay: `yes`, `no`, `unknown`.
    declared: [u64; 3],
    /// All of them, up to the insert day of the run.
    seen: u64,
    as_of: u16,
}

impl NoOther {
    fn events(&self) -> u64 {
        self.declared.iter().sum()
    }

    /// The object of the documents, with the denominators `of` of its month. `None`: the relay has no event of the month,
    /// so there is no share.
    pub(super) fn object(&self, of: Option<&MonthCoverage>) -> Option<SeenOnNoOther> {
        let [yes, no, unknown] = self.declared;
        let events = self.events();
        Some(SeenOnNoOther {
            month: month_name(self.month),
            as_of: date(self.as_of.into()),
            events,
            // an import that was removed since the run leaves fewer events than the run counted
            share: share(events, self.seen.max(events))?,
            declared: YesNoUnknown { yes, no, unknown },
            relays_covered: of.map(|c| c.relays_covered),
            relays_collected: of.map(|c| c.relays_collected),
            weighted_share: of.and_then(|c| c.weighted_share),
            low_coverage: of.map(|c| c.low_coverage),
        })
    }
}

/// The events of the months `runs`, each with the insert day of its run, on the relay `relay` or on each relay that has
/// some.
pub(super) async fn no_other(
    r: Reads<'_>,
    relay: Option<u32>,
    runs: &BTreeMap<u32, u16>,
) -> Result<Vec<NoOther>, ReadError> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let list = |of: Vec<String>| of.join(", ");
    let months = list(runs.keys().map(u32::to_string).collect());
    let days = list(runs.values().map(u16::to_string).collect());
    let one = and_relay(relay);
    let sql = format!(
        "SELECT relay, month, sum(yes), sum(no), sum(unknown), sum(seen) FROM (\
           SELECT relay, month, if(declared = 'yes', n, 0) AS yes, if(declared = 'no', n, 0) AS no, \
                  if(declared = 'unknown', n, 0) AS unknown, 0 AS seen \
           FROM bigbrotr.seen_only_here WHERE month IN ({months}){one} \
           UNION ALL \
           SELECT relay, month, 0, 0, 0, n FROM bigbrotr.relay_kind_month FINAL \
           WHERE month IN ({months}) AND ins <= transform(month, [{months}], [{days}], 0){one}) \
         GROUP BY relay, month ORDER BY relay, month"
    );
    let rows: Vec<(u32, u32, u64, u64, u64, u64)> =
        r.rows("events on no other relay", &sql, &[]).await?;
    let row = |(relay, month, yes, no, unknown, seen)| NoOther {
        relay,
        month,
        declared: [yes, no, unknown],
        seen,
        as_of: runs.get(&month).copied().unwrap_or_default(),
    };
    Ok(rows.into_iter().map(row).collect())
}

/// `rows` with the denominators of each month, and these denominators.
async fn with_coverage(
    r: Reads<'_>,
    rows: Vec<NoOther>,
    day: u16,
) -> Result<(Vec<SeenOnNoOther>, PageCoverage<MonthCoverage>), ReadError> {
    let last = rows.last().map(|row| row.month);
    let months = rows.iter().map(|row| row.month).collect();
    let coverage = of_months(r, months, last, day).await?;
    let items = rows.iter().filter_map(|row| {
        let month = month_name(row.month);
        row.object(coverage.months.iter().find(|c| c.month == month))
    });
    Ok((items.collect(), coverage))
}

/// The condition for the rows of one relay, none for every relay.
pub(super) fn and_relay(relay: Option<u32>) -> String {
    relay.map_or_else(String::new, |id| format!(" AND relay = {id}"))
}

/// Whether collect reads the relay now.
pub(super) async fn is_collected(r: Reads<'_>, relay: u32) -> Result<bool, ReadError> {
    let sql = format!(
        "SELECT argMax(url, discovered_at), toString(argMax(network, discovered_at)), \
                ifNull((SELECT argMax(to_state, at) FROM bigbrotr.relay_state_log WHERE relay = {relay}) = 'active', false) \
         FROM bigbrotr.relays WHERE id = {relay} AND network != 'import' \
           AND dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) = id GROUP BY id"
    );
    let known: Vec<(String, String, bool)> = r.rows("relay of the registry", &sql, &[]).await?;
    let is_collected = |(url, network, is_active): &(String, String, bool)| {
        r.q.collect.collects(url, network, *is_active)
    };
    Ok(known.iter().any(is_collected))
}

/// An extra of the answer, with no value where it has a word.
fn of_extra<T>(read: Result<T, MissingWord>) -> (Option<T>, Option<MissingWord>) {
    match read {
        Ok(read) => (Some(read), None),
        Err(word) => (None, Some(word)),
    }
}
