//! `stats cited`: the events that the most different authors referred to on one insert day, from `cited_day`, each with
//! its stored body.

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{
    AuthorRankRun, CitedDoc, CitedEvent, CitedFormat, CitedMeaning, CitedParams, Denominator,
    Missing, MissingWord, Only, Period, Question, Reference,
};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::periods::Periods;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging};
use super::frame::{Frame, Origin, Reads, Start, Tables};
use crate::cost::costed;
use crate::cursor::hex32;
use crate::texts::Named;
use crate::walk::Loc;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["cited_day"],
    daily: &[],
    monthly: &[],
    by_run: None,
    origin: Origin::Record,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct CitedAsk {
    pub reference: Reference,
    /// With `Stored`, only the events that this record has and the caller may read.
    pub only: Option<Only>,
    /// The insert day of the answer, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// A row of `cited_day`; the five counts are in the order of `COUNTS`.
#[derive(Row, Deserialize)]
struct Counted {
    /// From 1 on, among all the events of the day.
    place: u64,
    id: String,
    authors: u64,
    ranked: u64,
    /// The run that `ranked` is of (`rank_runs`); 0: none.
    run: u32,
    counts: (u64, u64, u64, u64, u64),
    /// Where the event lay at the count: its `created_at`, its kind and the first 4 bytes of its author.
    stored_at: Vec<(u64, u16, [u8; 4])>,
}

impl Counted {
    fn named(&self) -> Option<Named> {
        let id = hex32(&self.id).map(EventId)?;
        let places = self.stored_at.iter().map(|at| Loc::of(&id, *at)).collect();
        Some(Named { id, places })
    }
}

/// The five counts of an item, each with its reference.
const COUNTS: [(&str, Reference); 5] = [
    ("items.replies", Reference::Reply),
    ("items.quotes", Reference::Quote),
    ("items.reactions", Reference::Reaction),
    ("items.reposts", Reference::Repost),
    ("items.zaps", Reference::Zap),
];

/// The events of one insert day, the one with the most different authors first, then by id. A page has at most the bytes
/// of a page of events (docs/spec/api.md#page-bytes): the items that have no room are on the next one.
pub async fn cited(
    q: &Query,
    ask: &CitedAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<CitedDoc, ReadError> {
    // an item holds its event and the marks of now, and a prune takes them away: no later reader gets this answer
    costed(q, budget, async {
    let word = ask.reference.word();
    let mut filter = Filter::new(Period::Month);
    filter.arg("reference", word);
    filter.word(format!("reference {word}"));
    if let Some(only) = ask.only {
        filter.arg("only", only.word());
        filter.word(format!("only {}", only.word()));
    }

    let r = Reads::new(q, budget);
    let start = Start::Page(ask.as_of, page);
    let frame: Frame<1> = Frame::open(r, Question::Cited, filter, &TABLES, start).await?;
    // The key of an item is its place on the day.
    let [before] = frame.key.unwrap_or_default();
    let of_day = format!("FROM bigbrotr.cited_day FINAL WHERE ins = {} AND ref = '{word}'", frame.day);
    // one that came after the count, or that the count says of nobody, has its row in the index alone
    let stored_ids = format!(
        " AND (notEmpty(stored_at) OR toFixedString(substring(target, 1, 8), 8) IN ( \
            SELECT id8 FROM bigbrotr.id_index WHERE id8 IN ( \
              SELECT toFixedString(substring(target, 1, 8), 8) {of_day} AND empty(stored_at))))"
    );
    let sql = format!(
        "SELECT place, lower(hex(target)) AS id, authors, ranked, run, counts, stored_at \
         FROM (SELECT row_number() OVER (ORDER BY authors DESC, target) AS place, target, authors, ranked, run, stored_at, \
                      (replies, quotes, reactions, reposts, zaps) AS counts {of_day}) \
         WHERE place > {before}{} ORDER BY place LIMIT {}",
        if ask.only.is_some() { &*stored_ids } else { "" },
        frame.limit + 1,
    );
    let look = match ask.only {
        Some(Only::Stored) => Some(q.look(Locator::IdIndex).await?),
        None => None,
    };
    let mut found: Vec<Counted> = r.rows("cited events of the day", &sql, &[]).await?;
    if let Some(before) = look {
        // an event that the index does not have yet would be left out of the list
        q.missed(&before).await?;
    }
    let mut has_next = found.len() > frame.limit;
    found.truncate(frame.limit);
    let mut last = found.last().map(|c| c.place);

    let periods = r.periods().await?;
    let mut missing = Missing::default();
    let mut ranking = None;
    let mut known = |(field, reference): (&str, Reference)| {
        let word = unknown(q, &periods, frame.day, reference);
        missing.0.extend(word.map(|word| (field.to_owned(), word)));
        word.is_none()
    };
    let items = if known(("items", ask.reference)) {
        let [replies, quotes, reactions, reposts, zaps] = COUNTS.map(&mut known);
        let named: Vec<Named> = found.iter().filter_map(Counted::named).collect();
        let mut texts = Box::pin(q.texts(&named, r.rest)).await?;
        if texts.rows < found.len() && texts.word.is_none() {
            found.truncate(texts.rows);
            (has_next, last) = (true, found.last().map(|c| c.place));
        }
        missing.0.extend(texts.missing.0);
        missing.0.extend(texts.word.map(|word| ("items.event".to_owned(), word)));
        // a prune took an event of which the count or the index still has the place
        let mut row = 0..;
        found.retain(|c| {
            let is_read = row.next().is_some_and(|row| row < texts.rows);
            ask.only.is_none() || !is_read || texts.of.contains_key(&c.id)
        });
        // A day is counted with one run, so the first row names it for all.
        let run = found.first().map_or(0, |c| c.run);
        if q.ranks && run != 0 {
            ranking = r.within(q.run(run, r.rest)).await?.as_ref().map(AuthorRankRun::from);
        }
        if ranking.is_none() && !found.is_empty() {
            missing.0.push(("items.ranked".to_owned(), MissingWord::NotMeasured));
        }
        let items = found.into_iter().map(|c| {
            let event = texts.of.remove(&c.id);
            let n = c.counts;
            CitedEvent {
                id: c.id,
                authors: c.authors,
                ranked: ranking.is_some().then_some(c.ranked),
                replies: replies.then_some(n.0),
                quotes: quotes.then_some(n.1),
                reactions: reactions.then_some(n.2),
                reposts: reposts.then_some(n.3),
                zaps: zaps.then_some(n.4),
                level: event.as_ref().map(|e| e.level),
                marks: event.as_ref().map(|e| e.marks),
                event: event.map(|e| e.event),
            }
        });
        frame.known(q, items.collect(), ("items", &[]), &mut missing)?
    } else {
        None
    };
    let next = last.filter(|_| has_next).map(|place| frame.next([place]));
    let complete = frame.complete(&mut missing);
    let page = frame.page(next);
    Ok(CitedDoc {
        format: CitedFormat::V1,
        meaning: CitedMeaning::Sentence,
        params: CitedParams {
            reference: ask.reference,
            only: ask.only,
        },
        ranking,
        items,
        missing,
        complete,
        citation: frame.citation(Denominator::None),
        page,
    })
    })
    .await
}

/// Why no reference of this kind is known on the insert day `day`: of none of its kinds the events of that day are all
/// stored with their tags.
pub(super) fn unknown(
    q: &Query,
    periods: &Periods,
    day: u16,
    reference: Reference,
) -> Option<MissingWord> {
    let mut word = None;
    for kind in reference.kinds() {
        match periods.known_on(&q.kinds, *kind, day, TABLES.needed[0]) {
            Ok(()) => return None,
            // that events came and were not counted says more than that some never came
            Err(why) if word != Some(MissingWord::NotMeasured) => word = Some(why),
            Err(_) => {}
        }
    }
    word
}
