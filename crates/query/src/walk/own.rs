//! The events that this installation signed, among those that a relay serves (docs/spec/api.md#archive-relay, "Own
//! events"). `own_events` of PostgreSQL has one version of each address with its exact bytes, and `events` can have copies
//! that came back from the network. A filter that names the signing key, or ids, reads both; of an address the newer
//! version is served, once.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use bigbrotr_core::doc::EventBody;
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_store::pg::rows::own_events::{Stored, Wanted};

use super::marks::Versioned;
use super::{Item, Reads};
use crate::cursor::Key;
use crate::filter::{Filter, MAX_LIMIT, MAX_VALUES};
use crate::live::signed;
use crate::party::Share;
use crate::{FloorSet, Publication, Query, ReadError, RowCount};

/// The rows of `own_events` in one read of a set, whose bytes stay for as long as they are read (start value).
const SET_PART: u16 = 5_000;

/// Whose own events a filter reads.
pub(super) enum Owned {
    /// Of these keys, which its `authors` names.
    By(Vec<[u8; 32]>),
    /// Those of its ids.
    Named,
}

/// One own event.
pub(super) struct Own {
    pub(super) key: Key,
    pubkey: String,
    pub(super) id: String,
    kind: u16,
    d: String,
    /// The bytes that were signed and pushed; empty in a set, which has the keys alone.
    pub(super) json: String,
}

/// The version of each address that `own_events` holds, by its key and address.
pub(super) struct Held(HashMap<([u8; 32], String), (u64, Reverse<EventId>)>);

impl Held {
    /// Whether the version of the address of `copy` is newer, or is this event.
    pub(super) fn has_for(&self, copy: &Versioned<'_>) -> bool {
        let Some((pubkey, id)) = bytes(copy.pubkey).zip(bytes(copy.id)) else {
            return false;
        };
        let held = self.0.get(&(pubkey, copy.address()));
        held.is_some_and(|held| *held >= (copy.created_at, Reverse(EventId(id))))
    }
}

pub(super) fn bytes(hex: &str) -> Option<[u8; 32]> {
    hex::decode(hex).ok()?.try_into().ok()
}

impl Own {
    /// The event of a row that meets `f`; its `Key` alone when it does not.
    fn read(row: Stored, f: &Filter) -> Result<(Key, Option<Own>), ReadError> {
        let wrong = || ReadError::Row {
            view: "own_events",
            detail: "a row whose bytes are no event".to_owned(),
        };
        let json = String::from_utf8(row.event).map_err(|_| wrong())?;
        let body: EventBody = serde_json::from_str(&json).map_err(|_| wrong())?;
        let event = signed(&body).ok_or_else(wrong)?;
        let key = Key {
            at: event.created_at,
            id: event.id,
        };
        let own = f.matches(&event).then(|| Own {
            key,
            pubkey: body.pubkey,
            id: body.id,
            kind: body.kind,
            d: row.addr.split_once(':').map_or("", |(_, d)| d).to_owned(),
            json,
        });
        Ok((key, own))
    }

    pub(super) fn version(&self) -> Option<Versioned<'_>> {
        Versioned::new(self.kind, &self.pubkey, || &self.d, self.key.at, &self.id)
    }
}

impl Query {
    /// Whose own events `f` reads; `None` where it reads none.
    async fn owned(&self, f: &Filter) -> Result<Option<Owned>, ReadError> {
        if self.own.is_empty() || f.search.is_some() {
            return Ok(None);
        }
        if f.authors.is_empty() {
            return Ok((!f.ids.is_empty()).then_some(Owned::Named));
        }
        let authors: Vec<[u8; 32]> = f.authors.iter().map(|key| key.0).collect();
        let pg = self.coordination.lock().await;
        let signers = pg.own_signers(&self.own, &authors).await?;
        let signers: Vec<[u8; 32]> = signers.into_iter().map(|(key, _)| key).collect();
        Ok((!signers.is_empty()).then_some(Owned::By(signers)))
    }

    /// What `f` reads of a floor set; `None`: it names no service key, or the events of one by their subjects or ids, which
    /// are few.
    pub async fn floor_set(&self, f: &Filter) -> Result<Option<FloorSet>, ReadError> {
        const SETS: [u16; 2] = [5, 30_382];
        let is_few = !f.ids.is_empty() || f.tags.contains_key(&'d') || f.search.is_some();
        let has_set = f.kinds.is_empty() || f.kinds.iter().any(|kind| SETS.contains(kind));
        if !self.own.contains(&Publication::Nip85) || f.authors.is_empty() || is_few || !has_set {
            return Ok(None);
        }
        let authors: Vec<[u8; 32]> = f.authors.iter().map(|key| key.0).collect();
        let pg = self.coordination.lock().await;
        let signers = pg.own_signers(&[Publication::Nip85], &authors).await?;
        Ok(match signers.len() {
            0 => None,
            n if n == authors.len() => Some(FloorSet::Alone),
            _ => Some(FloorSet::WithOthers),
        })
    }

    /// Whether no own event can meet `f`.
    pub(crate) async fn signs_none(&self, f: &Filter) -> Result<bool, ReadError> {
        match self.owned(f).await? {
            None => Ok(true),
            Some(Owned::By(_)) => Ok(false),
            Some(Owned::Named) => {
                let wanted = Wanted {
                    publications: self.own.to_vec(),
                    ids: f.ids.iter().map(|id| id.0).collect(),
                    limit: 1,
                    ..Wanted::default()
                };
                let pg = self.coordination.lock().await;
                Ok(pg.own_events(&wanted).await?.is_empty())
            }
        }
    }
}

impl Reads<'_> {
    /// The installation signs no event of a restricted kind, so a party has none of them.
    pub(super) async fn owned(&self, f: &Filter) -> Result<Option<Owned>, ReadError> {
        match self.share {
            Share::Open => self.q.owned(f).await,
            _ => Ok(None),
        }
    }

    /// The next `n` rows of `own_events` for `f` after `page`: those that meet it, newest first, and the position after
    /// them; `None` at the end.
    async fn own_part(
        &self,
        f: &Filter,
        owned: &Owned,
        page: Option<Key>,
        n: u16,
    ) -> Result<(Vec<Own>, Option<Key>), ReadError> {
        // the time of the request ends these reads too
        self.remaining(f)?;
        let seconds = |at: u64| i64::try_from(at).unwrap_or(i64::MAX);
        let wanted = Wanted {
            publications: self.q.own.to_vec(),
            pubkeys: match owned {
                Owned::By(signers) => signers.clone(),
                Owned::Named => Vec::new(),
            },
            ids: f.ids.iter().map(|id| id.0).collect(),
            kinds: f.kinds.iter().map(|kind| i32::from(*kind)).collect(),
            addrs: addresses(f),
            since: f.since.map(seconds),
            until: f.until.map(seconds),
            after: page.map(|key| (seconds(key.at), key.id.0)),
            limit: i64::from(n),
        };
        let rows = self.q.coordination.lock().await.own_events(&wanted).await?;
        RowCount::add_here(u64::try_from(rows.len()).unwrap_or(u64::MAX));
        let is_last = rows.len() < usize::from(n);
        let mut events = Vec::with_capacity(rows.len());
        let mut end = None;
        for row in rows {
            let (key, own) = Own::read(row, f)?;
            end = Some(key);
            events.extend(own);
        }
        Ok((events, end.filter(|_| !is_last)))
    }

    /// The own events of `f` after `page` that stand, newest first; more than `most` when there are more.
    pub(super) async fn own(
        &mut self,
        f: &Filter,
        owned: &Owned,
        mut page: Option<Key>,
        most: usize,
    ) -> Result<Vec<Own>, ReadError> {
        let mut found = Vec::new();
        loop {
            let (read, end) = self.own_part(f, owned, page, MAX_LIMIT).await?;
            found.extend(self.not_replaced(f, read, Own::version).await?);
            if end.is_none() || found.len() > most {
                return Ok(found);
            }
            page = end;
        }
    }

    /// All of them, without their bytes.
    async fn own_keys(&mut self, f: &Filter, owned: &Owned) -> Result<Vec<Own>, ReadError> {
        let (mut all, mut page) = (Vec::new(), None);
        loop {
            let (read, end) = self.own_part(f, owned, page, SET_PART).await?;
            all.extend(read.into_iter().map(|own| Own {
                json: String::new(),
                ..own
            }));
            if end.is_none() {
                return self.not_replaced(f, all, Own::version).await;
            }
            page = end;
        }
    }

    /// The versions of `own_events` for the addresses of `copies`; those of every address of the keys of `owned` when
    /// they are many.
    pub(super) async fn held<T: Item>(
        &self,
        owned: &Owned,
        copies: &[T],
    ) -> Result<Held, ReadError> {
        let copies: Vec<Versioned<'_>> = copies.iter().filter_map(Item::version).collect();
        let pubkeys: Vec<[u8; 32]> = match owned {
            Owned::By(signers) => signers.clone(),
            Owned::Named => {
                let keys: HashSet<_> = copies.iter().filter_map(|c| bytes(c.pubkey)).collect();
                keys.into_iter().collect()
            }
        };
        if copies.is_empty() || pubkeys.is_empty() {
            return Ok(Held(HashMap::new()));
        }
        let is_few = copies.len() <= MAX_VALUES;
        let addrs = is_few.then(|| copies.iter().map(Versioned::address).collect::<Vec<_>>());
        let pg = self.q.coordination.lock().await;
        let rows = pg
            .own_versions(&self.q.own, &pubkeys, addrs.as_deref())
            .await?;
        let rows = rows.into_iter().map(|row| {
            let at = u64::try_from(row.created_at).unwrap_or(0);
            ((row.pubkey, row.addr), (at, Reverse(EventId(row.id))))
        });
        Ok(Held(rows.collect()))
    }

    /// The `created_at` and the id of the events of `f` that `own_events` or a copy of them holds, each once, and the
    /// filter of the rest of `f`, if there is one.
    pub(super) async fn own_set(
        &mut self,
        f: &Filter,
        owned: &Owned,
    ) -> Result<(Vec<(u64, EventId)>, Option<Filter>), ReadError> {
        let (mine, rest) = match owned {
            Owned::Named => (f.clone(), None),
            Owned::By(signers) => {
                let of = |is_mine: bool| Filter {
                    authors: Vec::from_iter(
                        f.authors
                            .iter()
                            .copied()
                            .filter(|PubKey(key)| signers.contains(key) == is_mine),
                    ),
                    ..f.clone()
                };
                let rest = of(false);
                (of(true), (!rest.authors.is_empty()).then_some(rest))
            }
        };
        let own = self.own_keys(f, owned).await?;
        let mut copies = self.versions(&mine).await?;
        let held = self.held(owned, &copies).await?;
        copies.retain(|copy| copy.version().is_none_or(|copy| !held.has_for(&copy)));
        let taken: HashSet<(&str, String)> = copies
            .iter()
            .filter_map(Item::version)
            .map(|copy| (copy.pubkey, copy.address()))
            .collect();
        let stands = |own: &&Own| {
            own.version()
                .is_none_or(|v| !taken.contains(&(v.pubkey, v.address())))
        };
        let own = own.iter().filter(stands).map(|own| own.key);
        let keys = own.map(Ok).chain(copies.iter().map(Item::key));
        let set = keys.map(|key| key.map(|key| (key.at, key.id)));
        let mut set = set.collect::<Result<Vec<_>, _>>()?;
        // a copy of an event with no versions, such as a deletion
        set.sort_unstable();
        set.dedup();
        Ok((set, rest))
    }
}

/// The addresses that the kinds and the `d` values of `f` name, when they are few; none: any.
fn addresses(f: &Filter) -> Vec<String> {
    let Some(values) = f.tags.get(&'d') else {
        return Vec::new();
    };
    if f.kinds.len() * values.len() > MAX_VALUES {
        return Vec::new();
    }
    let pairs = f
        .kinds
        .iter()
        .flat_map(|kind| values.iter().map(move |d| (kind, d)));
    pairs.map(|(kind, d)| format!("{kind}:{d}")).collect()
}
