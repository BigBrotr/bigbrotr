//! The events that this installation signed, among those that a relay serves (docs/spec/api.md#archive-relay, "Own
//! events"). `own_events` of PostgreSQL has one version of each address with its exact bytes, and `events` can have copies
//! that came back from the network. A filter that names the key of the monitor, or ids, reads both; of an address the
//! newer version is served, once. A service key is no key of a person and signs nothing but NIP-85, about 82,000 events
//! that can all have come back: a filter that names it gets them from the table alone.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::doc::EventBody;
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_store::lookup::{Asked, d_of, latest};
use bigbrotr_store::pg::rows::own_events::{Stored, Wanted};

use super::marks::Versioned;
use super::{Item, Reads, join, unhex};
use crate::cursor::Key;
use crate::filter::{Filter, MAX_LIMIT, MAX_VALUES};
use crate::live::signed;
use crate::party::Share;
use crate::{Publication, Query, ReadError, RowCount};

/// The keys of a set of NIP-85 events in one read (start value).
const KEYS_PART: u16 = 5_000;

/// Whose own events a filter reads.
pub(super) enum Owned {
    /// Of these keys, which its `authors` names.
    By(Vec<[u8; 32]>),
    /// Those of its ids.
    Named,
}

/// One own event.
pub(super) struct Own {
    publication: Publication,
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
            publication: row.publication,
            key,
            pubkey: body.pubkey,
            id: body.id,
            kind: body.kind,
            d: row.addr.split_once(':').map_or("", |(_, d)| d).to_owned(),
            json,
        });
        Ok((key, own))
    }

    /// Which version it is of its address, to hold it against those of the record; `None` where the table alone says which
    /// one stands: of a service key, and of a kind that has no versions.
    pub(super) fn version(&self) -> Option<Versioned<'_>> {
        match self.publication {
            Publication::Nip66 => {
                Versioned::new(self.kind, &self.pubkey, || &self.d, self.key.at, &self.id)
            }
            Publication::Nip85 => None,
        }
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
        let signers = self.signers(Publication::Nip66, f).await?;
        Ok((!signers.is_empty()).then_some(Owned::By(signers)))
    }

    /// The authors of `f` that sign for `publication`, while it is one whose events are served.
    async fn signers(
        &self,
        publication: Publication,
        f: &Filter,
    ) -> Result<Vec<[u8; 32]>, ReadError> {
        if !self.own.contains(&publication) || f.authors.is_empty() || f.search.is_some() {
            return Ok(Vec::new());
        }
        let authors: Vec<[u8; 32]> = f.authors.iter().map(|key| key.0).collect();
        let pg = self.coordination.lock().await;
        Ok(pg.own_signers(publication, &authors).await?)
    }

    /// The service keys among the authors of `f`, in their order.
    pub(crate) async fn service_keys(&self, f: &Filter) -> Result<Vec<PubKey>, ReadError> {
        let keys = self.signers(Publication::Nip85, f).await?;
        let is_one = |key: &PubKey| keys.contains(&key.0);
        Ok(f.authors.iter().copied().filter(is_one).collect())
    }

    /// Whether the authors of `f` are keys of this installation alone.
    pub(crate) async fn is_of_own_keys(&self, f: &Filter) -> Result<bool, ReadError> {
        let mut keys = self.signers(Publication::Nip85, f).await?;
        keys.extend(self.signers(Publication::Nip66, f).await?);
        Ok(!f.authors.is_empty() && f.authors.iter().all(|key| keys.contains(&key.0)))
    }

    /// Whether `f` asks for a floor set, the assertions of a service key and its deletions, which are as many as the ranking
    /// says (docs/spec/nip85.md#serve): its authors are service keys alone, and it names no subject and no id, which are few.
    pub async fn is_of_floor_set(&self, f: &Filter) -> Result<bool, ReadError> {
        const SETS: [u16; 2] = [5, 30_382];
        let is_few = !f.ids.is_empty() || f.tags.contains_key(&'d');
        let has_set = f.kinds.is_empty() || f.kinds.iter().any(|kind| SETS.contains(kind));
        if f.authors.is_empty() || is_few || !has_set {
            return Ok(false);
        }
        Ok(self.service_keys(f).await?.len() == f.authors.len())
    }

    /// Whether no own event can meet `f`.
    pub(crate) async fn signs_none(&self, f: &Filter) -> Result<bool, ReadError> {
        if !self.service_keys(f).await?.is_empty() {
            return Ok(false);
        }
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

    /// What `f` asks of `own_events` after `page`, `n` rows of it.
    fn wanted(&self, f: &Filter, owned: &Owned, page: Option<Key>, n: u16) -> Wanted {
        let seconds = |at: u64| i64::try_from(at).unwrap_or(i64::MAX);
        Wanted {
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
        let wanted = self.wanted(f, owned, page, n);
        let rows = self.q.coordination.lock().await.own_events(&wanted).await?;
        RowCount::add_here(count(rows.len()));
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

    /// The first events of `f` after `page`, more than its `limit` when there are more, and the position after them; `None`
    /// at the end. The authors of `f` are service keys.
    pub(super) async fn ranks(
        &self,
        f: &Filter,
        mut page: Option<Key>,
    ) -> Result<(Vec<(Key, String)>, Option<Key>), ReadError> {
        let owned = Owned::By(f.authors.iter().map(|key| key.0).collect());
        // the row over the limit says that there are more; a tag is looked for in the bytes of the events
        let n = match f.tags.is_empty() {
            true => f.limit.saturating_add(1),
            false => MAX_LIMIT,
        };
        let mut found = Vec::new();
        loop {
            let (read, end) = self.own_part(f, &owned, page, n).await?;
            found.extend(read.into_iter().map(|own| (own.key, own.json)));
            if end.is_none() || found.len() > usize::from(f.limit) {
                return Ok((found, end));
            }
            page = end;
        }
    }

    /// The keys of all of them, part by part and with no bytes, while `take` wants more.
    async fn rank_keys(
        &self,
        f: &Filter,
        mut take: impl FnMut(Vec<Key>) -> bool,
    ) -> Result<(), ReadError> {
        let owned = Owned::By(f.authors.iter().map(|key| key.0).collect());
        let mut page = None;
        loop {
            let (keys, end) = if f.tags.is_empty() {
                self.remaining(f)?;
                let wanted = self.wanted(f, &owned, page, KEYS_PART);
                let keys = self.q.coordination.lock().await.own_keys(&wanted).await?;
                RowCount::add_here(count(keys.len()));
                let keys = keys.into_iter().map(|(at, id)| Key {
                    at: at.unsigned_abs(),
                    id: EventId(id),
                });
                let keys: Vec<Key> = keys.collect();
                let is_last = keys.len() < usize::from(KEYS_PART);
                let end = keys.last().copied().filter(|_| !is_last);
                (keys, end)
            } else {
                let (own, end) = self.own_part(f, &owned, page, MAX_LIMIT).await?;
                (own.into_iter().map(|own| own.key).collect(), end)
            };
            if !take(keys) || end.is_none() {
                return Ok(());
            }
            page = end;
        }
    }

    /// The number of the events of `f`, whose authors are service keys: the engine counts them, but for a tag, which it does
    /// not know.
    pub(super) async fn rank_count(&self, f: &Filter) -> Result<u64, ReadError> {
        if f.tags.is_empty() {
            self.remaining(f)?;
            let owned = Owned::By(f.authors.iter().map(|key| key.0).collect());
            let wanted = self.wanted(f, &owned, None, 0);
            let n = self.q.coordination.lock().await.own_count(&wanted).await?;
            RowCount::add_here(n);
            return Ok(n);
        }
        let mut n = 0;
        let take = |keys: Vec<Key>| {
            n += count(keys.len());
            true
        };
        self.rank_keys(f, take).await?;
        Ok(n)
    }

    /// The `created_at` and the id of the same events; more than `most` when there are more.
    pub(super) async fn rank_ids(
        &self,
        f: &Filter,
        most: usize,
    ) -> Result<Vec<(u64, EventId)>, ReadError> {
        let mut ids = Vec::new();
        let take = |keys: Vec<Key>| {
            ids.extend(keys.into_iter().map(|key| (key.at, key.id)));
            ids.len() <= most
        };
        self.rank_keys(f, take).await?;
        Ok(ids)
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
            found.extend(self.not_replaced(f, read).await?);
            if end.is_none() || found.len() > most {
                return Ok(found);
            }
            page = end;
        }
    }

    /// `own` without the versions that a later one of the record has replaced, whether `f` takes that one or not. The keys of
    /// an installation are few and their addresses many, so the versions of the keys are read whole.
    async fn not_replaced(&mut self, f: &Filter, mut own: Vec<Own>) -> Result<Vec<Own>, ReadError> {
        let versions = || own.iter().filter_map(Own::version);
        let kinds: BTreeSet<u16> = versions().map(|v| v.kind).collect();
        let pubkeys: BTreeSet<[u8; 32]> = versions().filter_map(|v| bytes(v.pubkey)).collect();
        if kinds.is_empty() {
            return Ok(own);
        }
        let key = format!(
            "kind IN ({}) AND pubkey IN ({})",
            join(kinds),
            join(pubkeys.iter().map(|key| unhex(key)))
        );
        let asked = Asked {
            closed: &key,
            stored: &key,
            d: &d_of(""),
        };
        let day = self.last_day(f).await?;
        let sql = [format!(
            "SELECT kind, lower(hex(pubkey)), lower(hex(BLAKE3(d))), w.1, lower(hex(bitNot(w.2))) FROM ({})",
            latest(day, &asked)
        )];
        self.expect(&sql, f, u64::MAX).await?;
        let winners = self.winners(f, &sql).await?;
        own.retain(|own| own.version().is_none_or(|v| !v.is_replaced(&winners)));
        Ok(own)
    }

    /// All of them, without their bytes.
    async fn own_keys(&mut self, f: &Filter, owned: &Owned) -> Result<Vec<Own>, ReadError> {
        let (mut all, mut page) = (Vec::new(), None);
        loop {
            let (read, end) = self.own_part(f, owned, page, MAX_LIMIT).await?;
            all.extend(read.into_iter().map(|own| Own {
                json: String::new(),
                ..own
            }));
            if end.is_none() {
                return self.not_replaced(f, all).await;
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

fn count(rows: usize) -> u64 {
    u64::try_from(rows).unwrap_or(u64::MAX)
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
