//! What a relay serves of the record (docs/spec/api.md#archive-relay, "One set for `REQ`, `COUNT` and NIP-77"): the
//! events of a filter that are stored `full` and that no newer version has replaced. A page of a `REQ`, the number of a
//! `COUNT` and the records of a NIP-77 session are all read here. A page walks, as every page. A whole set walks where
//! its events are few; where they are many it is one scan of `events`, because each event of a walk costs a granule.

use std::cmp::Reverse;

use bigbrotr_core::doc::EventBody;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{EventId, Kind};
use serde::Deserialize;

use super::estimate::sum;
use super::marks::Versioned;
use super::{Body, FINAL, Item, Reads, SET, Source, between, one_of, tagged, unhex};
use crate::cursor::Key;
use crate::filter::Filter;
use crate::plan;
use crate::slice::Slicer;
use crate::{ReadError, ServedEvent};

/// The value of the first `d` tag of an addressable event `e`, as `marks` reads it. The other kinds have the `d` of a
/// replaceable one, and no row of `current` when they have no versions.
const D: &str =
    "if(e.kind >= 30000 AND e.kind < 40000, arrayFirst(t -> t[1] = 'd', e.tags)[2], '')";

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

/// As a relay sends it.
pub(crate) fn json(event: &EventBody) -> Result<String, ReadError> {
    serde_json::to_string(event).map_err(|e| ReadError::Row {
        view: "events",
        detail: e.to_string(),
    })
}

impl Reads<'_> {
    /// The events of the page of `f` after `page`, newest first, and the position after them; `None` when `f` has no more.
    /// They have at most `bytes`, or are one event.
    pub(crate) async fn served(
        mut self,
        f: &Filter,
        page: Option<Key>,
        bytes: u64,
    ) -> Result<(Vec<ServedEvent>, Option<Key>), ReadError> {
        self.is_served = true;
        self.page_bytes = bytes;
        let limit = usize::from(f.limit);
        let owned = self.owned(f).await?;
        let own = match &owned {
            Some(owned) => self.own(f, owned, page, limit).await?,
            None => Vec::new(),
        };
        let (mut rows, mut next) = self.bodies_of_page(f, page, None).await?;
        if let Some(owned) = &owned {
            // the row over the `limit` says that there are more, also when the own versions replace rows of this page
            if next.is_none() && rows.len() > limit {
                next = rows.last().map(Body::key).transpose()?;
            }
            let held = self.held(owned, &rows).await?;
            rows.retain(|row| row.version().is_none_or(|copy| !held.has_for(&copy)));
        }
        let place = |key: Key| (Reverse(key.at), key.id);
        let mut events = Vec::with_capacity(own.len() + rows.len());
        for own in &own {
            // the copy of a newer version comes first, and `held` has dropped the older ones
            let taken = |row: &Body| {
                let of = |v: Versioned<'_>| (v.pubkey.to_owned(), v.address());
                row.version().map(of) == own.version().map(of)
            };
            let key = own.key();
            if next.is_none_or(|next| place(key) <= place(next)) && !rows.iter().any(taken) {
                events.push((key, own.json.clone()));
            }
        }
        for row in rows {
            events.push((row.key()?, json(&row.whole())?));
        }
        events.sort_by_key(|(key, _)| place(*key));
        // the bodies of `events` are inside `bytes`; those of `own_events` come on top
        let mut room = events.len().min(limit);
        if !own.is_empty() {
            let lens = events[..room].iter().scan(0, |sum, (_, json)| {
                *sum += u64::try_from(json.len()).unwrap_or(u64::MAX);
                Some(*sum)
            });
            room = lens.take_while(|sum| *sum <= bytes).count().max(1);
        }
        if events.len() > room {
            events.truncate(room);
            next = events.last().map(|(key, _)| *key);
        }
        let events = events.into_iter().map(|(key, json)| ServedEvent {
            created_at: key.at,
            id: key.id,
            json,
        });
        Ok((events.collect(), next))
    }

    /// The number of the events of `f`.
    pub(crate) async fn served_count(mut self, f: &Filter) -> Result<u64, ReadError> {
        self.is_served = true;
        let Some(owned) = self.owned(f).await? else {
            return self.number(f).await;
        };
        let (own, rest) = self.own_set(f, &owned).await?;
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

    /// The `created_at` and the id of the events of `f`, in no order; one more than `most` when there are more.
    pub(crate) async fn served_ids(
        mut self,
        f: &Filter,
        most: usize,
    ) -> Result<Vec<(u64, EventId)>, ReadError> {
        self.is_served = true;
        let Some(owned) = self.owned(f).await? else {
            return self.ids(f, most).await;
        };
        let (mut ids, rest) = self.own_set(f, &owned).await?;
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
        let keys = self.walked(f, most).await?.into_iter();
        let keys = keys.map(|row| row.key().map(|key| (key.at, key.id)));
        keys.collect()
    }

    /// The same with what says which version each is.
    pub(super) async fn versions(&mut self, f: &Filter) -> Result<Vec<Record>, ReadError> {
        if let Some(from) = self.scan(f).await? {
            let settings = self.q.settings(FINAL);
            let sql = format!("SELECT {} {from} {settings}", Record::COLUMNS);
            return self.fetch(&sql, f).await;
        }
        self.walked(f, usize::MAX).await
    }

    async fn walked(&mut self, f: &Filter, most: usize) -> Result<Vec<Record>, ReadError> {
        let mut rows = Vec::new();
        self.walk(f, None, None, Some(most), |more| rows.extend(more))
            .await?;
        rows.truncate(most);
        Ok(rows)
    }

    /// The events of `f` as one statement, from `FROM` on, counted against the budget; `None` where a walk costs less or
    /// alone can say it.
    async fn scan(&mut self, f: &Filter) -> Result<Option<String>, ReadError> {
        if plan::fixed(f).is_some() || f.search.is_some() || f.relay.is_some() {
            return Ok(None);
        }
        let range = between(f.since.unwrap_or(0), f.until);
        let mut key = Vec::new();
        if !f.kinds.is_empty() {
            key.push(one_of("kind", &f.kinds));
        }
        if !f.authors.is_empty() {
            let authors: Vec<String> = f.authors.iter().map(|a| unhex(&a.0)).collect();
            key.push(one_of("pubkey", &authors));
        }
        let key: String = key.iter().map(|c| format!(" AND {c}")).collect();
        // the version that stands is as new as the one that it replaced
        let current = format!("FROM bigbrotr.current WHERE 1{key}");
        let has_versions = |kind: &u16| Kind(*kind).has_versions();
        let mut costs = vec![format!(
            "SELECT created_at FROM bigbrotr.events WHERE 1{key}{range}"
        )];
        let mut from = "FROM bigbrotr.events AS e FINAL".to_owned();
        let mut stands = "";
        if f.kinds.is_empty() || f.kinds.iter().any(has_versions) {
            costs.push(format!("SELECT kind {current}"));
            let is_addressable = |kind: &u16| Kind(*kind).class() == Some(KindClass::Addressable);
            // only then the tags are read
            let d = if f.kinds.is_empty() || f.kinds.iter().any(is_addressable) {
                D
            } else {
                "''"
            };
            from.push_str(&format!(
                " LEFT JOIN (SELECT kind, pubkey, d, max(w) AS w {current} GROUP BY kind, pubkey, d \
                 HAVING w.1 >= {}) AS c ON c.kind = e.kind AND c.pubkey = e.pubkey AND c.d = {d}",
                f.since.unwrap_or(0)
            ));
            stands = " AND c.w <= (e.created_at, bitNot(e.id))";
        }
        let mut rows = Vec::new();
        for sql in &costs {
            rows.push(self.estimated(sql, f).await?);
        }
        let is_held = rows
            .get(1)
            .is_none_or(|rows| rows.is_some_and(|n| n <= SET));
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
        let path = self.cheapest(f, plan::paths(f)).await?;
        let source = Source::of(&path, f, &self.relay);
        let whole = Slicer::new(f.since, super::now(), self.budget.max_rows_to_read).whole(f.until);
        let rows = self.rows_of(&source, f, &whole).await?;
        let events = rows.iter().flatten().min().copied().unwrap_or(u64::MAX);
        Ok(sum(&rows).map_or(u64::MAX, |read| read.saturating_add(plan::bodies(events))))
    }
}
