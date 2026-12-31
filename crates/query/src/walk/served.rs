//! What a relay serves of the record (docs/spec/api.md#archive-relay, "One set for `REQ`, `COUNT` and NIP-77"): the
//! events of a filter that are stored `full` and that no newer version has replaced. A page of a `REQ`, the number of a
//! `COUNT` and the records of a NIP-77 session are all read here. A page walks, as every page. A whole set walks where
//! its events are few; where they are many it is one scan of `events`, because each event of a walk costs a granule.

use std::cmp::Reverse;
use std::collections::HashSet;

use bigbrotr_core::doc::EventBody;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{EventId, Kind};
use bigbrotr_store::lookup::{Keys, d_of, latest, versioned};
use serde::Deserialize;

use super::estimate::sum;
use super::marks::Versioned;
use super::{Body, FINAL, Item, Reads, SET, Source, between, of_kinds, tagged};
use crate::cursor::Key;
use crate::doors::USE_SQL;
use crate::filter::Filter;
use crate::party::{Part, Share};
use crate::plan;
use crate::slice::Slicer;
use crate::{ReadError, ServedEvent};

/// The key of an event, and what says which version it is.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub(super) struct Record {
    id: String,
    pubkey: String,
    kind: u16,
    created_at: u64,
    d: String,
}

/// The same of a scan, as short as a million of them must be.
#[derive(clickhouse::Row, Deserialize)]
struct Stamp {
    created_at: u64,
    id: [u8; 32],
}

impl Item for Record {
    const COLUMNS: &'static str = "lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, \
        e.created_at AS created_at, if(e.kind >= 30000 AND e.kind < 40000, \
        arrayFirst(t -> t[1] = 'd', e.tags)[2], '') AS d";
    const IS_CUT: bool = false;
    fn created_at(&self) -> u64 {
        self.created_at
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn bytes(&self) -> u64 {
        0
    }
    fn found(&self) -> u64 {
        0
    }
    fn version(&self) -> Option<Versioned<'_>> {
        Versioned::new(
            self.kind,
            &self.pubkey,
            || &self.d,
            self.created_at,
            &self.id,
        )
    }
}

/// The place of an event on a page.
fn place(key: Key) -> (Reverse<u64>, EventId) {
    (Reverse(key.at), key.id)
}

/// As a relay sends it.
pub(crate) fn json(event: &EventBody) -> Result<String, ReadError> {
    serde_json::to_string(event).map_err(|e| ReadError::Row {
        view: "events",
        detail: e.to_string(),
    })
}

impl Reads<'_> {
    /// The first `limit` events of `parts` and of the service keys of `ranks` after `page`, newest first, and the position
    /// after them; `None` when there are no more. They have at most `bytes`, or are one event.
    pub(crate) async fn served(
        mut self,
        parts: &[Part],
        ranks: Option<&Filter>,
        limit: u16,
        page: Option<Key>,
        bytes: u64,
    ) -> Result<(Vec<ServedEvent>, Option<Key>), ReadError> {
        self.page_bytes = bytes;
        let mut events: Vec<(Key, String)> = Vec::new();
        // the nearest place where a part has stopped before its end: behind it, that part can have more
        let mut reached: Option<Key> = None;
        for part in parts {
            self.turn_to(part);
            let read = self.page_of(&part.filter, page).await;
            let (more, end) = read.map_err(|e| self.of_party(e))?;
            events.extend(more);
            reached = reached.into_iter().chain(end).min_by_key(|key| place(*key));
        }
        if let Some(f) = ranks {
            let (more, end) = self.ranks(f, page).await?;
            events.extend(more);
            reached = reached.into_iter().chain(end).min_by_key(|key| place(*key));
        }
        self.none_missed().await?;
        events.retain(|(key, _)| reached.is_none_or(|end| place(*key) <= place(end)));
        events.sort_by_key(|(key, _)| place(*key));
        // each part is inside `bytes`, and so not all of them together, nor the events of `own_events`
        let mut sum = 0u64;
        let fits = |(_, json): &&(Key, String)| {
            sum = sum.saturating_add(u64::try_from(json.len()).unwrap_or(u64::MAX));
            sum <= bytes
        };
        let of_limit = events.iter().take(usize::from(limit));
        let room = of_limit.take_while(fits).count().max(1);
        if events.len() > room {
            events.truncate(room);
            reached = events.last().map(|(key, _)| *key);
        }
        let events = events.into_iter().map(|(key, json)| ServedEvent {
            created_at: key.at,
            id: key.id,
            json,
        });
        Ok((events.collect(), reached))
    }

    /// Reads `part` from now on: its walk starts at the start, and the budget goes on.
    fn turn_to(&mut self, part: &Part) {
        self.is_served = true;
        self.q = match part.share {
            Share::Open => self.asked,
            _ => self.asked.whole(),
        };
        self.share = part.share.clone();
        (self.first, self.at, self.full, self.held) = (None, None, None, 0);
    }

    /// A refusal in the words of the filter of the client, which has neither the kinds nor the keys of a party's part.
    fn of_party(&self, e: ReadError) -> ReadError {
        match e {
            ReadError::QueryTooBroad { budget, cause, .. } if self.share != Share::Open => {
                ReadError::QueryTooBroad {
                    budget,
                    cause,
                    fix: vec!["narrow since/until".to_owned(), USE_SQL.to_owned()],
                    fits: None,
                }
            }
            e => e,
        }
    }

    /// The events of the page of `f` after `page`, in no order, and the position where the read of the record stopped
    /// before its end.
    async fn page_of(
        &mut self,
        f: &Filter,
        page: Option<Key>,
    ) -> Result<(Vec<(Key, String)>, Option<Key>), ReadError> {
        let keys = self.owned(f);
        let own = match keys.is_empty() {
            true => Vec::new(),
            false => self.own(f, &keys, page, usize::from(f.limit)).await?,
        };
        let (mut rows, mut next) = self.bodies_of_page(f, page, None).await?;
        if !keys.is_empty() {
            // the row over the `limit` says that there are more, also when the own versions replace rows of this page
            if next.is_none() && rows.len() > usize::from(f.limit) {
                next = rows.last().map(Body::key).transpose()?;
            }
            let held = self.held(&keys, &rows).await?;
            rows.retain(|row| row.version().is_none_or(|copy| !held.has_for(&copy)));
            // the copies of events with no versions, such as a deletion
            let ids: HashSet<&str> = own.iter().map(|own| own.id.as_str()).collect();
            rows.retain(|row| !ids.contains(row.id.as_str()));
        }
        let mut events = Vec::with_capacity(own.len() + rows.len());
        for own in own {
            // the copy of a newer version comes first, and `held` has dropped the older ones
            let taken = |row: &Body| {
                let same = |(a, b): (Versioned<'_>, Versioned<'_>)| {
                    a.pubkey == b.pubkey && a.address() == b.address()
                };
                row.version().zip(own.version()).is_some_and(same)
            };
            if !rows.iter().any(taken) {
                events.push((own.key, own.json));
            }
        }
        for row in rows {
            events.push((row.key()?, json(&row.whole())?));
        }
        Ok((events, next))
    }

    /// The number of the events of `parts` and `ranks`.
    pub(crate) async fn served_count(
        mut self,
        parts: &[Part],
        ranks: Option<&Filter>,
    ) -> Result<u64, ReadError> {
        let mut n = 0u64;
        for part in parts {
            self.turn_to(part);
            let count = self.count_of(&part.filter).await;
            n = n.saturating_add(count.map_err(|e| self.of_party(e))?);
        }
        if let Some(f) = ranks {
            n = n.saturating_add(self.rank_count(f).await?);
        }
        self.none_missed().await?;
        Ok(n)
    }

    async fn count_of(&mut self, f: &Filter) -> Result<u64, ReadError> {
        let keys = self.owned(f);
        if keys.is_empty() {
            return self.number(f).await;
        }
        let (own, rest) = self.own_set(f, &keys).await?;
        let rest = match rest {
            Some(rest) => self.number(&rest).await?,
            None => 0,
        };
        Ok(rest + u64::try_from(own.len()).unwrap_or(u64::MAX))
    }

    /// The number of the events of `f` that `events` holds.
    async fn number(&mut self, f: &Filter) -> Result<u64, ReadError> {
        if let Some(from) = self.scan(f).await? {
            let sql = format!("SELECT count() {from} {}", self.q.settings(FINAL));
            return Ok(self.fetch::<u64>(&sql, f).await?.into_iter().sum());
        }
        let mut n = 0;
        let take = |rows: Vec<Record>| n += rows.len();
        self.walk(f, None, None, None, take).await?;
        Ok(u64::try_from(n).unwrap_or(u64::MAX))
    }

    /// The `created_at` and the id of the events of `parts` and `ranks`, in no order; more than `most` when there are more.
    pub(crate) async fn served_ids(
        mut self,
        parts: &[Part],
        ranks: Option<&Filter>,
        most: usize,
    ) -> Result<Vec<(u64, EventId)>, ReadError> {
        let mut ids = Vec::new();
        for part in parts {
            if ids.len() > most {
                return Ok(ids);
            }
            self.turn_to(part);
            let more = self.ids_of(&part.filter, most).await;
            ids.extend(more.map_err(|e| self.of_party(e))?);
        }
        if let Some(f) = ranks {
            ids.extend(self.rank_ids(f, most).await?);
        }
        self.none_missed().await?;
        Ok(ids)
    }

    async fn ids_of(&mut self, f: &Filter, most: usize) -> Result<Vec<(u64, EventId)>, ReadError> {
        let keys = self.owned(f);
        if keys.is_empty() {
            return self.ids(f, most).await;
        }
        let (mut ids, rest) = self.own_set(f, &keys).await?;
        if let Some(rest) = rest {
            ids.extend(self.ids(&rest, most).await?);
        }
        Ok(ids)
    }

    /// The same of the events of `f` that `events` holds.
    async fn ids(&mut self, f: &Filter, most: usize) -> Result<Vec<(u64, EventId)>, ReadError> {
        let most = most.saturating_add(1);
        if let Some(from) = self.scan(f).await? {
            let settings = self.q.settings(FINAL);
            let columns = "e.created_at AS created_at, e.id AS id";
            let sql = format!("SELECT {columns} {from} LIMIT {most} {settings}");
            let rows = self.fetch::<Stamp>(&sql, f).await?.into_iter();
            return Ok(rows.map(|row| (row.created_at, EventId(row.id))).collect());
        }
        // A row takes six times the memory of its key, so only the keys are kept.
        let (mut keys, mut wrong) = (Vec::new(), None);
        let take = |rows: Vec<Record>| {
            for row in rows {
                match row.key() {
                    Ok(key) => keys.push((key.at, key.id)),
                    Err(e) => wrong = Some(e),
                }
            }
        };
        self.walk(f, None, None, Some(most), take).await?;
        keys.truncate(most);
        wrong.map_or(Ok(keys), Err)
    }

    /// The same with what says which version each is.
    pub(super) async fn versions(&mut self, f: &Filter) -> Result<Vec<Record>, ReadError> {
        if let Some(from) = self.scan(f).await? {
            let settings = self.q.settings(FINAL);
            let sql = format!("SELECT {} {from} {settings}", Record::COLUMNS);
            return self.fetch(&sql, f).await;
        }
        let mut rows = Vec::new();
        self.walk(f, None, None, Some(usize::MAX), |more| rows.extend(more))
            .await?;
        Ok(rows)
    }

    /// The events of `f` as one statement, from `FROM` on, counted against the budget; `None` where a walk costs less or
    /// alone can say it.
    async fn scan(&mut self, f: &Filter) -> Result<Option<String>, ReadError> {
        if plan::fixed(f).is_some() || f.search.is_some() || f.relay.is_some() {
            return Ok(None);
        }
        // a few versions, each by its key
        if self.named(f).is_some() {
            return Ok(None);
        }
        // the key of `events` has no `p` tag: a scan would read the events of others
        if matches!(self.share, Share::Addressed { .. }) {
            return Ok(None);
        }
        let range = between(f.since.unwrap_or(0), f.until);
        let mut key: Vec<String> = of_kinds("kind", f).into_iter().collect();
        if !f.authors.is_empty() {
            // once for all the reads of the statement: as literals 1,000 of them pass the longest text of one
            let authors = "SELECT toFixedString(unhex(arrayJoin({authors:Array(String)})), 32)";
            key.push(format!("pubkey IN ({authors})"));
        }
        let key: String = key.iter().map(|c| format!(" AND {c}")).collect();
        let has_versions = |kind: &u16| Kind(*kind).has_versions();
        let mut costs = vec![format!(
            "SELECT created_at FROM bigbrotr.events WHERE 1{key}{range}"
        )];
        let mut from = "FROM bigbrotr.events AS e FINAL".to_owned();
        let mut stands = String::new();
        if f.kinds.is_empty() || f.kinds.iter().any(has_versions) {
            let (day, all) = (self.last_day(f).await?, format!("1{key}"));
            costs.push(format!("SELECT kind FROM bigbrotr.current WHERE 1{key}"));
            costs.push(format!(
                "SELECT created_at FROM bigbrotr.events WHERE 1{key} AND ins > {day}"
            ));
            let is_addressable = |kind: &u16| Kind(*kind).class() == Some(KindClass::Addressable);
            // only then the tags are read
            let has_d = f.kinds.is_empty() || f.kinds.iter().any(is_addressable);
            let d = |of: &str| if has_d { d_of(of) } else { "''".to_owned() };
            let asked = Keys {
                closed: &all,
                stored: &all,
                d: &d(""),
            };
            from.push_str(&format!(
                " LEFT JOIN (SELECT * FROM ({}) WHERE w.1 >= {}) AS c \
                 ON c.kind = e.kind AND c.pubkey = e.pubkey AND c.d = {}",
                latest(day, &asked),
                f.since.unwrap_or(0),
                d("e.")
            ));
            stands = format!(
                " AND (c.w = (e.created_at, bitNot(e.id)) OR NOT {})",
                versioned("e.kind")
            );
        }
        let mut rows = Vec::new();
        for sql in &costs {
            rows.push(self.estimated(sql, f).await?);
        }
        // the winners and the versions since: the engine holds both
        let is_held = rows[1..].iter().all(|n| n.is_some_and(|n| n <= SET));
        let Some(cost) = sum(&rows).filter(|n| is_held && self.has_room(*n)) else {
            return Ok(None);
        };
        if cost > self.walk_cost(f).await? {
            return Ok(None);
        }
        self.spent += cost;
        let key = key
            .replace(" AND kind", " AND e.kind")
            .replace(" AND pubkey", " AND e.pubkey");
        let range = range.replace("created_at", "e.created_at");
        let tags = if f.tags.is_empty() {
            String::new()
        } else {
            format!(" AND {}", tagged(f, "e.tags"))
        };
        Ok(Some(format!(
            "{from} WHERE e.level = 'full'{key}{range}{tags}{stands}"
        )))
    }

    /// About the rows that a walk over every event of `f` reads, as the estimate of its best path says it.
    async fn walk_cost(&mut self, f: &Filter) -> Result<u64, ReadError> {
        let path = self.cheapest(f, self.paths(f)).await?;
        let source = Source::of(&path, f, &self.relay);
        let whole =
            Slicer::new(f.since, super::now_s(), self.budget.max_rows_to_read).whole(f.until);
        let rows = self.rows_of(&source, f, &whole).await?;
        let events = rows.iter().flatten().min().copied().unwrap_or(u64::MAX);
        Ok(sum(&rows).map_or(u64::MAX, |read| read.saturating_add(plan::bodies(events))))
    }
}
