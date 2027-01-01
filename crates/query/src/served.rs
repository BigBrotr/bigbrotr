//! What the relay of this installation serves: the events that are kept whole and that no newer version has replaced, and
//! those that this installation signed itself. Of these `own_events` of PostgreSQL has the newest version of each address;
//! the record can have copies that came back from the network. A service key signs nothing but NIP-85, and tens of thousands
//! of events of one second: a filter of such keys alone is answered from that table.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use bigbrotr_core::doc::Sought;
use bigbrotr_core::filter::{Filter, MAX_LIMIT, MAX_VALUES};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{EventId, Kind, Level, PubKey};
use bigbrotr_pages::event::Signed;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::pg::rows::own_events::{Publication, Signer, Wanted};

use crate::lists::{By, Found, Key, Page, Place, cut};
use crate::reader::{Reader, whole};
use crate::stored::{Address, Conditions, Kept, Mark, Stored, Version, key};
use crate::{Budget, Query, ReadError};

/// The assertions of a service key and its deletions.
const FLOOR_SET: [u16; 2] = [5, 30_382];
/// The keys of one read of own events.
const OWN_KEYS: i64 = 5_000;
/// The events of one step through a whole set, without their texts.
const MARKS: usize = 10_000;
/// So many addresses are asked by themselves, in one statement.
const AT_ONCE: usize = 1_000;
/// A count up to here is exact.
const COUNTED: usize = 20_000;

/// The number of the events that a relay serves for a filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServedCount {
    pub count: u64,
    /// It has the events too that are not served: of a part of their text, or replaced by a newer version.
    pub is_about: bool,
}

/// An event that is read from the record, or from the own events.
trait Served: Version + Clone {
    fn of(event: Stored) -> Self;
}

impl Served for Stored {
    fn of(event: Stored) -> Stored {
        event
    }
}

impl Served for Mark {
    fn of(event: Stored) -> Mark {
        Mark {
            d: event.d().to_owned(),
            id: event.id,
            pubkey: event.pubkey,
            created_at: event.created_at,
            kind: event.kind,
        }
    }
}

/// How a filter is divided: the record gives the events of the one, the own events those of the other.
struct Parts {
    record: Option<Filter>,
    own: Option<Filter>,
    keys: Vec<[u8; 32]>,
}

impl Parts {
    fn of(f: &Filter, signers: &[Signer]) -> Parts {
        let is_asked = |s: &&Signer| f.authors.is_empty() || f.authors.contains(&PubKey(s.pubkey));
        let signers: Vec<&Signer> = signers.iter().filter(is_asked).collect();
        let of_service = |key: &PubKey| {
            let is = |s: &&&Signer| s.publication == Publication::Nip85 && s.pubkey == key.0;
            signers.iter().any(|s| is(&s))
        };
        let mut record = f.clone();
        record.authors.retain(|key| !of_service(key));
        Parts {
            record: (f.authors.is_empty() || !record.authors.is_empty()).then_some(record),
            own: (!signers.is_empty()).then(|| f.clone()),
            keys: signers.iter().map(|s| s.pubkey).collect(),
        }
    }
}

impl Query {
    /// The keys of this installation whose events a relay serves now.
    pub async fn own_signers(&self) -> Result<Vec<Signer>, ReadError> {
        if self.own.is_empty() {
            return Ok(Vec::new());
        }
        let mut signers = self.coordination.lock().await.own_signers().await?;
        signers.retain(|s| s.is_served && self.own.contains(&s.publication));
        Ok(signers)
    }

    /// Those whose events `f` can ask for: none for words, or with no author and no id. A read asks for them once and
    /// compares here, so a key that a stranger names is looked for in no table.
    async fn signers_for(&self, f: &Filter) -> Result<Vec<Signer>, ReadError> {
        if f.words.is_some() || (f.authors.is_empty() && f.ids.is_empty()) {
            return Ok(Vec::new());
        }
        self.own_signers().await
    }

    /// Whether `f` asks for a floor set, which has as many events as the ranking says: its authors are service keys alone,
    /// and it names no subject and no id, which are few.
    pub async fn is_of_floor_set(&self, f: &Filter) -> Result<bool, ReadError> {
        let is_few = !f.ids.is_empty() || f.tags.contains_key(&'d');
        let has_set = f.kinds.is_empty() || f.kinds.iter().any(|kind| FLOOR_SET.contains(kind));
        if f.authors.is_empty() || is_few || !has_set {
            return Ok(false);
        }
        let parts = Parts::of(f, &self.signers_for(f).await?);
        Ok(parts.record.is_none())
    }

    /// Whether the authors of `f` are keys of this installation alone.
    pub(crate) async fn is_of_own_keys(&self, f: &Filter) -> Result<bool, ReadError> {
        let signers = self.signers_for(f).await?;
        let is_own = |key: &PubKey| signers.iter().any(|s| s.pubkey == key.0);
        Ok(!f.authors.is_empty() && f.authors.iter().all(is_own))
    }

    /// Whether the installation keeps no kind of `f` whole, by its configuration alone.
    pub fn stores_none_whole(&self, f: &Filter) -> bool {
        let is_whole = |kind: &u16| self.kinds.level(Kind(*kind)) == Level::Full;
        !f.kinds.is_empty() && !f.kinds.iter().any(is_whole)
    }

    /// Whether it keeps no kind of `f` whole and signed no event of `f`, so that a relay has nothing for it.
    pub async fn serves_none(&self, f: &Filter) -> Result<bool, ReadError> {
        if !self.stores_none_whole(f) {
            return Ok(false);
        }
        let parts = Parts::of(f, &self.signers_for(f).await?);
        let Some(own) = parts.own.filter(|own| own.authors.is_empty()) else {
            return Ok(parts.keys.is_empty());
        };
        let wanted = wanted(&own, &parts.keys, None, 1);
        let pg = self.coordination.lock().await;
        Ok(pg.own_events(&wanted).await?.is_empty())
    }

    /// The events that a relay serves for `f`: a page, which can be short, or empty, and have a `next`.
    pub async fn served(&self, f: &Filter, page: Page, budget: Budget) -> Result<Found, ReadError> {
        let reader = Reader::new(self, Sought::Event, budget);
        let parts = Parts::of(f, &self.signers_for(f).await?);
        Box::pin(reader.served(&parts, page)).await
    }

    /// The `created_at` and the id of all of them, the newest first; more than `most` when there are more.
    pub async fn served_ids(
        &self,
        f: &Filter,
        most: usize,
        budget: Budget,
    ) -> Result<Vec<(u64, EventId)>, ReadError> {
        let reader = Reader::new(self, Sought::Event, budget);
        let parts = Parts::of(f, &self.signers_for(f).await?);
        Box::pin(reader.served_ids(f, &parts, most)).await
    }

    /// How many they are; of many the number of the lists, which has the events too that are not served.
    pub async fn served_count(&self, f: &Filter, budget: Budget) -> Result<ServedCount, ReadError> {
        let reader = Reader::new(self, Sought::Event, budget);
        let about = |counts: Vec<(u64, u64)>| ServedCount {
            count: counts.iter().map(|(_, n)| n).sum(),
            is_about: true,
        };
        let parts = Parts::of(f, &self.signers_for(f).await?);
        // the table of the own events says how many it has
        if let (None, Some(own)) = (
            &parts.record,
            parts.own.as_ref().filter(|f| f.tags.is_empty()),
        ) {
            let wanted = wanted(own, &parts.keys, None, 0);
            let count =
                reader.registry(async { self.coordination.lock().await.own_count(&wanted).await });
            return Ok(ServedCount {
                count: count.await?,
                is_about: false,
            });
        }
        if f.is_all() {
            let counts = reader.count(f, By::All).await?;
            if counts.iter().map(|(_, n)| n).sum::<u64>() > whole(COUNTED) {
                return Ok(about(counts));
            }
        }
        let ids = Box::pin(reader.served_ids(f, &parts, COUNTED)).await?;
        if ids.len() > COUNTED {
            return Ok(about(reader.count(f, By::All).await?));
        }
        Ok(ServedCount {
            count: whole(ids.len()),
            is_about: false,
        })
    }
}

impl Reader<'_> {
    async fn served<T: Served>(self, parts: &Parts, page: Page) -> Result<Found<T>, ReadError> {
        let mut record = Found {
            events: Vec::new(),
            next: None,
        };
        if let Some(f) = &parts.record {
            record = match addresses(f) {
                Some(addresses) => self.at_addresses(f, &addresses, page).await?,
                None => {
                    let mut found = self.list::<T>(f, Kept::Whole, page).await?;
                    let replaced = self.replaced(&found.events).await?;
                    found.events.retain(|event| !replaced.contains(&event.id()));
                    found
                }
            };
        }
        let Some(own) = &parts.own else {
            return Ok(record);
        };
        let newer = self.replaced_by_own(&parts.keys, &record.events).await?;
        record.events.retain(|event| !newer.contains(&event.id()));
        let own = self.own::<T>(own, &parts.keys, page).await?;

        // behind the place where the first of the two reads stopped, the other one alone knows its events
        let ends = [record.next, own.next].into_iter().flatten();
        let end = ends.min_by_key(|place| (Reverse(place.created_at), place.id));
        let mut events = record.events;
        events.extend(own.events);
        events.retain(|event| end.is_none_or(|end| !end.is_before(event)));
        events.sort_by_key(|event| (Reverse(event.key().created_at), event.id()));
        events.dedup_by_key(|event| event.id());
        let next = match events.get(page.limit.saturating_sub(1)) {
            Some(last) if events.len() > page.limit => Some(Place::of(last)),
            _ => end,
        };
        events.truncate(page.limit);
        Ok(Found { events, next })
    }

    /// The newest version of each of `addresses` that `f` takes: the profiles and the lists of some people, or an article,
    /// with none of the versions before them.
    async fn at_addresses<T: Served>(
        self,
        f: &Filter,
        addresses: &[Address],
        page: Page,
    ) -> Result<Found<T>, ReadError> {
        let before = self.query.look(Locator::Lists).await?;
        before.complete()?;
        let newest = self.newest(addresses).await?;
        let keys: Vec<Key> = newest
            .iter()
            .map(|((kind, pubkey, _), (at, id))| key(*at, *kind, pubkey, &id.0))
            .collect();
        let of = Conditions::new(f, Kept::Whole, None).behind(page.after.as_ref());
        let read = self.events::<T>(&keys, &of, page.bytes).await?;
        self.query.missed(&before).await?;
        let end = read.ends();
        // a key has the start of an id alone
        let is_newest = |event: &T| {
            let place = (event.key().created_at, Reverse(event.id()));
            event
                .address()
                .is_some_and(|of| newest.get(&of) == Some(&place))
        };
        let events = read.events.into_iter().filter(is_newest).collect();
        Ok(cut(events, page.limit, end))
    }

    async fn served_ids(
        self,
        f: &Filter,
        parts: &Parts,
        most: usize,
    ) -> Result<Vec<(u64, EventId)>, ReadError> {
        let mut ids = Vec::new();
        if parts.record.is_none() && f.tags.is_empty() {
            let mut after = None;
            loop {
                let wanted = wanted(f, &parts.keys, after, OWN_KEYS);
                let keys = self.registry(async {
                    self.query.coordination.lock().await.own_keys(&wanted).await
                });
                let keys = keys.await?;
                let is_last = keys.len() < usize::try_from(OWN_KEYS).unwrap_or(0);
                let places = keys
                    .into_iter()
                    .map(|(at, id)| (at.unsigned_abs(), EventId(id)));
                ids.extend(places);
                after = ids.last().map(|(created_at, id)| Place {
                    created_at: *created_at,
                    id: *id,
                });
                if is_last || ids.len() > most {
                    return Ok(ids);
                }
            }
        }
        let mut page = Page {
            after: None,
            limit: MARKS,
            bytes: u64::MAX,
        };
        loop {
            let found = self.served::<Mark>(parts, page).await?;
            ids.extend(
                found
                    .events
                    .iter()
                    .map(|event| (event.created_at, event.id)),
            );
            if found.next.is_none() || ids.len() > most {
                return Ok(ids);
            }
            page.after = found.next;
        }
    }

    /// The own events of `f` that no newer version of the record has replaced. Of a service key the table alone says which
    /// version stands.
    async fn own<T: Served>(
        self,
        f: &Filter,
        keys: &[[u8; 32]],
        page: Page,
    ) -> Result<Found<T>, ReadError> {
        let wrong = || ReadError::Row {
            view: "own_events",
            detail: "a row whose bytes are no event".to_owned(),
        };
        // the one over the limit says that there are more; a tag is looked for in the events
        let most = match f.tags.is_empty() {
            true => page.limit.saturating_add(1).min(MAX_LIMIT.into()),
            false => MAX_LIMIT.into(),
        };
        let wanted = wanted(f, keys, page.after, i64::try_from(most).unwrap_or(i64::MAX));
        let rows = self.registry(async {
            self.query
                .coordination
                .lock()
                .await
                .own_events(&wanted)
                .await
        });
        let rows = rows.await?;
        let has_more = rows.len() == most;
        let (mut of_service, mut others, mut end, mut bytes) = (Vec::new(), Vec::new(), None, 0);
        for row in &rows {
            let event: Signed = serde_json::from_slice(&row.event).map_err(|_| wrong())?;
            let event = stored(event).ok_or_else(wrong)?;
            end = has_more.then(|| Place::of(&event));
            bytes += event.size();
            let is_asked = event.event().is_some_and(|event| f.takes(&event));
            if is_asked {
                match row.publication {
                    Publication::Nip85 => of_service.push(T::of(event.clone())),
                    Publication::Nip66 => others.push(T::of(event.clone())),
                }
            }
            if bytes >= page.bytes {
                end = Some(Place::of(&event));
                break;
            }
        }
        let replaced = self.replaced(&others).await?;
        others.retain(|event| !replaced.contains(&event.id()));
        others.extend(of_service);
        Ok(Found {
            events: others,
            next: end,
        })
    }

    /// Those of `copies` of the record, signed with one of `keys`, of which the own events have a newer version.
    async fn replaced_by_own<T: Version>(
        self,
        keys: &[[u8; 32]],
        copies: &[T],
    ) -> Result<HashSet<EventId>, ReadError> {
        let own = |event: &T| {
            let (kind, pubkey, d) = event.address()?;
            let is_own = keys.contains(&pubkey.0);
            is_own.then(|| (pubkey.0, format!("{kind}:{d}")))
        };
        let copies: Vec<_> = copies
            .iter()
            .filter_map(|copy| Some((copy, own(copy)?)))
            .collect();
        let mut held = HashMap::new();
        for copies in copies.chunks(MAX_VALUES) {
            let addresses: Vec<String> = copies.iter().map(|(_, (_, at))| at.clone()).collect();
            let rows = self.registry(async {
                let pg = self.query.coordination.lock().await;
                pg.own_versions(keys, Some(&addresses)).await
            });
            held.extend(rows.await?.into_iter().map(|row| {
                let at = u64::try_from(row.created_at).unwrap_or(0);
                ((row.pubkey, row.addr), (at, Reverse(EventId(row.id))))
            }));
        }
        let is_old = |(copy, address): &&(&T, ([u8; 32], String))| {
            let place = (copy.key().created_at, Reverse(copy.id()));
            held.get(address).is_some_and(|held| *held > place)
        };
        Ok(copies
            .iter()
            .filter(is_old)
            .map(|(copy, _)| copy.id())
            .collect())
    }
}

/// The addresses of all that `f` can take, when it names them: kinds of which the newest version stands, their authors and,
/// where a kind asks for it, each `d`.
fn addresses(f: &Filter) -> Option<Vec<Address>> {
    if f.kinds.is_empty() || !f.ids.is_empty() || f.words.is_some() || f.relay.is_some() {
        return None;
    }
    let none = [String::new()];
    let mut all = Vec::new();
    for kind in &f.kinds {
        let d = match Kind(*kind).class()? {
            KindClass::Replaceable => none.as_slice(),
            KindClass::Addressable => f.tags.get(&'d')?.as_slice(),
            _ => return None,
        };
        for author in &f.authors {
            all.extend(d.iter().map(|d| (*kind, *author, d.clone())));
        }
    }
    (1..=AT_ONCE).contains(&all.len()).then_some(all)
}

/// An own event as the record would give it.
fn stored(event: Signed) -> Option<Stored> {
    let bytes = |hex: &str| hex::decode(hex).ok()?.try_into().ok();
    Some(Stored {
        id: EventId(bytes(&event.id)?),
        pubkey: PubKey(bytes(&event.pubkey)?),
        created_at: event.created_at,
        kind: event.kind,
        tags: event.tags,
        content: Some(event.content?),
        sig: event.sig,
        insert_day: 0,
    })
}

/// What `f` asks of the events of `keys`.
fn wanted(f: &Filter, keys: &[[u8; 32]], after: Option<Place>, limit: i64) -> Wanted {
    let seconds = |at: u64| i64::try_from(at).unwrap_or(i64::MAX);
    let d = f
        .tags
        .get(&'d')
        .filter(|d| d.len() * f.kinds.len() <= MAX_VALUES);
    let addresses = |d: &String| {
        f.kinds
            .iter()
            .map(move |kind| format!("{kind}:{d}"))
            .collect::<Vec<_>>()
    };
    Wanted {
        pubkeys: keys.to_vec(),
        ids: f.ids.iter().map(|id| id.0).collect(),
        kinds: f.kinds.iter().map(|kind| i32::from(*kind)).collect(),
        addrs: d.into_iter().flatten().flat_map(addresses).collect(),
        since: f.since.map(seconds),
        until: f.until.map(seconds),
        after: after.map(|place| (seconds(place.created_at), place.id.0)),
        limit,
    }
}
