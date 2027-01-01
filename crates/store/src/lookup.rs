//! The key reads of v0.3 behind `bigbrotr event` and `bigbrotr relay` (docs/spec/code.md#interfaces,
//! docs/spec/api.md#query-core): one event, its sightings and its presence words, read from the `bb.*` lookup views
//! and the keys of the record as the ClickHouse user of the store, `reader` for the CLI; one relay, the relay list,
//! and the checks and readings of a relay, from the registry and the census rows. From v0.4 `query` calls the same
//! functions, with the limits of its request (`Door`). The views give the words and their proofs (`bb.copies_at`)
//! and the changes of the event (`bb.copy_changes_of`); this module counts them and fills the documents of `core::doc`, and adds no
//! rule of presence of its own. Beside them, the addresses of the relay counts (`address_counts`).

mod addresses;
mod candidates;
mod check;
mod choice;
mod collection;
mod current;
pub(crate) mod cursor;
mod door;
mod event;
mod evidence;
mod latest;
mod nip11;
mod others;
mod page;
mod pages;
pub(crate) mod registry;
mod relay;
mod relays;

use std::fmt;
use std::num::NonZeroU64;

use bigbrotr_core::EventId;
pub use bigbrotr_core::doc::RelayScope as Scope;
use bigbrotr_core::doc::{
    ChecksDoc, EventRelaysDoc, MissingWord, Nip11VersionDoc, Nip11VersionsDoc, PresenceWord,
    Provenance, ReadingsDoc, RelayCountsDoc, RelayDoc, RelayState, RelaysBy, RelaysDoc,
};
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::time::Time;
use bigbrotr_core::url::RelayUrl;
use serde::Deserialize;

use crate::locator::Locator;
use crate::locator::{Incomplete, Look};
use crate::migrations::{Target, view};
use crate::ops::Hooks;
use crate::reading::Read;
use crate::{Error, Store, ch_error};

pub use addresses::{AddressCount, address_counts};
pub(crate) use candidates::DOCUMENT as CANDIDATES;
pub use candidates::{Candidate, Candidates, last_tries, one as candidate};
pub use check::by_hand as checks_by_hand;
pub use collection::{Collections, Part};
pub use current::{AT_ONCE, Version, Versions, WHOLE_TEXT, is_text, text_hash};
pub use cursor::RelayPlace;
pub use door::{Door, Limit, Limits};
pub use event::{Found, Head, Plan, Seen};
pub use evidence::{LimitedCount, limited_rounds};
pub use latest::{Keys, at_once, d_of, latest, versioned};
pub use page::{EventRelayFilter, FirstRelays};
pub use pages::{CheckFilter, ReadingFilter};
pub use registry::{
    Address, Collect, Log, Registered, Relays, addresses, all as registered, excluded, one as registered_one,
    silent, starting,
};
pub use relay::{
    LISTED_DOWN_HOLD_S, SEEN_ON_NO_OTHER_HIGH, SEEN_ON_NO_OTHER_OF, place, silent_word,
};
pub use relays::{RelayFilter, Socket, Sort, collected_relays};

/// Why a lookup gives no document. Exit codes of docs/spec/cli.md#exit-codes.
#[derive(Debug)]
pub enum LookupError {
    /// No stored event, and the id index is complete (`404 not-found`).
    NotFound,
    /// No row in an `id_index` that can lack that of a stored event: the record may hold the event
    /// (`503 index-incomplete`, docs/spec/api.md#read-paths).
    IndexIncomplete(Incomplete),
    /// An author reference (`npub1…`, `nprofile1…`) where an event is asked.
    NotAnEvent,
    /// The relay of a presence question or of a relay document is not in the registry.
    NoRelay,
    /// The cursor of another list or filter (`400 cursor-filter-mismatch`).
    Cursor,
    /// A text that is no cursor of a page (`400 invalid-filter`).
    NoCursor,
    /// A view gave a row outside its documented words: a bug of the view, never an answer.
    Row {
        view: &'static str,
        detail: String,
    },
    Store(Error),
}

impl LookupError {
    pub fn exit_code(&self) -> u8 {
        match self {
            LookupError::NotFound | LookupError::NoRelay => 4,
            LookupError::IndexIncomplete(_) | LookupError::Row { .. } => 1,
            LookupError::NotAnEvent | LookupError::Cursor | LookupError::NoCursor => 2,
            LookupError::Store(e) => e.exit_code(),
        }
    }
}

impl From<Error> for LookupError {
    fn from(e: Error) -> LookupError {
        LookupError::Store(e)
    }
}

impl From<Incomplete> for LookupError {
    fn from(e: Incomplete) -> LookupError {
        LookupError::IndexIncomplete(e)
    }
}

impl fmt::Display for LookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LookupError::NotFound => f.write_str("not found: no event with this id in the record"),
            LookupError::IndexIncomplete(Incomplete { progress: None, .. }) => {
                f.write_str("cannot answer now: this event is being stored")
            }
            LookupError::IndexIncomplete(_) => f.write_str(
                "cannot answer now: the id index is being rebuilt, so the record may hold this event",
            ),
            LookupError::NotAnEvent => f.write_str("an author reference names no event"),
            LookupError::NoRelay => f.write_str("not found: no relay with this URL in the registry"),
            LookupError::Cursor | LookupError::NoCursor => {
                f.write_str("the cursor is not one of this list")
            }
            LookupError::Row { view, detail } => write!(f, "{view} gave a row outside its words: {detail}"),
            LookupError::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LookupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LookupError::Store(e) => Some(e),
            _ => None,
        }
    }
}

/// The event of `event_head` with its versions and the parts of `event_seen`.
#[cfg(feature = "testkit")]
pub async fn event(
    door: impl Into<Door<'_>>,
    input: &Input,
    at_ms: Option<i64>,
    now_ms: i64,
) -> Result<Found, LookupError> {
    let door = door.into();
    door.within(event_in(door, input, at_ms, now_ms, Hooks::default()))
        .await
}

/// The id of the current version of `coordinate`, without the document of `event`: `NotFound` when none is stored.
pub async fn current(
    door: impl Into<Door<'_>>,
    coordinate: &Coordinate,
) -> Result<EventId, LookupError> {
    let of = std::slice::from_ref(coordinate);
    let (versions, _) = door.into().versions(of).await?;
    let current = versions.into_iter().next().and_then(|of| of.current);
    current.map(|v| v.id).ok_or(LookupError::NotFound)
}

/// `event` with the hook of a test, awaited once between the look at `id_index` and the first read through it.
#[cfg(feature = "testkit")]
pub async fn event_with(
    store: &Store,
    input: &Input,
    at_ms: Option<i64>,
    now_ms: i64,
    hooks: Hooks<'_, ()>,
) -> Result<Found, LookupError> {
    event_in(store.into(), input, at_ms, now_ms, hooks).await
}

/// The event that `input` names, for `event_versions`, `event_seen` and `event_relays`, at `at_ms`: by default W, so what
/// live brought is in it at once; before the first epoch of collect `now_ms`, the time of the caller. An id goes through
/// `id_index`; an address gives the current version of its coordinate (docs/spec/data.md#current-state, future rule
/// included).
pub async fn event_head(
    door: impl Into<Door<'_>>,
    input: &Input,
    at_ms: Option<i64>,
    now_ms: i64,
) -> Result<Head, LookupError> {
    let door = door.into();
    door.within(head_in(door, input, at_ms, now_ms, Hooks::default()))
        .await
}

/// The stored versions of the coordinate of `head`, with whether another one is the current one: `None` and false for a
/// kind that has no coordinate.
pub async fn event_versions(
    door: impl Into<Door<'_>>,
    head: &Head,
) -> Result<(Option<NonZeroU64>, bool), LookupError> {
    let door = door.into();
    door.within(async { Reads::of(door).await?.versions_and_mark(head).await })
        .await
}

/// Where the event of `head` was seen, and with `first` its first relays too: those with one of these words, that many.
/// Both come from one read of each view.
pub async fn event_seen(
    door: impl Into<Door<'_>>,
    head: &Head,
    first: Option<(&[PresenceWord], usize)>,
) -> Result<(Seen, FirstRelays), LookupError> {
    let door = door.into();
    door.within(seen_in(door, head, first)).await
}

#[cfg(feature = "testkit")]
async fn event_in(
    door: Door<'_>,
    input: &Input,
    at_ms: Option<i64>,
    now_ms: i64,
    hooks: Hooks<'_, ()>,
) -> Result<Found, LookupError> {
    let head = head_in(door, input, at_ms, now_ms, hooks).await?;
    let versions = Reads::of(door).await?.versions_and_mark(&head).await?;
    let (seen, _) = seen_in(door, &head, None).await?;
    let Head { mut doc, plan, .. } = head;
    (doc.versions, doc.marks.replaced) = versions;
    seen.fill(&mut doc);
    Ok(Found { doc, plan })
}

async fn head_in(
    door: Door<'_>,
    input: &Input,
    at_ms: Option<i64>,
    now_ms: i64,
    mut hooks: Hooks<'_, ()>,
) -> Result<Head, LookupError> {
    let reads = Reads::of(door).await?;
    let asked_ms = at_ms;
    let (at_ms, before) = reads.start(at_ms, now_ms).await?;
    hooks.reached(|()| true).await;
    let (body, plan, versions) = match input {
        Input::Event(id) | Input::Hex(id) => {
            let body = reads.by_id(&hex::encode(id.0), &before).await?;
            (body, Plan::IdIndex, None)
        }
        Input::Address(c) => {
            let (body, versions) = reads.current(c).await?;
            (body, Plan::Address, versions)
        }
        Input::Author(_) => return Err(LookupError::NotAnEvent),
    };
    Ok(Head {
        d: event::d_tag(&body).to_owned(),
        doc: reads.bare(body, asked_ms).await?,
        plan,
        versions,
        at_ms,
        before,
    })
}

async fn seen_in(
    door: Door<'_>,
    head: &Head,
    first: Option<(&[PresenceWord], usize)>,
) -> Result<(Seen, FirstRelays), LookupError> {
    if head.doc.provenance == Provenance::Off {
        let seen = Seen::without(MissingWord::NotRecorded);
        return Ok((seen, FirstRelays::default()));
    }
    let reads = Reads::of(door).await?;
    let (seen, first) = reads.seen(&head.doc.event, head.at_ms, first).await?;
    if seen.sightings.is_none() {
        reads.unseen(head).await?;
    }
    Ok((seen, first))
}

/// The slow door of `event --scan --since D` (docs/spec/cli.md#event): reads `events` by `created_at` from `since`
/// (Unix seconds), with no `id_index`, so it answers while the id index is rebuilt. The sightings, the presence and
/// the write relays read through `id_index` (the lookup views), so they are `null` in its document. It reads whole
/// months, so no request limits it: the profile of the ClickHouse user holds (docs/spec/api.md#budget).
pub async fn event_scan(store: &Store, id: &EventId, since: u64) -> Result<Found, LookupError> {
    let reads = Reads::of(store.into()).await?;
    let body = reads.scan(id, since).await?;
    let d = event::d_tag(&body).to_owned();
    let mut doc = reads.bare(body, None).await?;
    (doc.versions, doc.marks.replaced) = reads.versions_of_event(&doc.event, &d).await?;
    let word = match doc.provenance {
        Provenance::Off => MissingWord::NotRecorded,
        Provenance::All => MissingWord::NotScanned,
    };
    Seen::without(word).fill(&mut doc);
    Ok(Found {
        doc,
        plan: Plan::Scan,
    })
}

/// Whether `after` is a cursor that a page of `event_relays` can take, for the event that `input` names and before it is looked
/// for. A cursor binds the id of its event, which an address gives only with the event: one of another event is found then.
pub fn relays_cursor(
    input: &Input,
    at: Option<Time>,
    now_ms: i64,
    filter: &EventRelayFilter,
    after: Option<&str>,
) -> Result<(), LookupError> {
    let id = match input {
        Input::Event(id) | Input::Hex(id) => Some(hex::encode(id.0)),
        Input::Address(_) | Input::Author(_) => None,
    };
    let of = id.as_deref().unwrap_or_default();
    match page::place(of, filter, at, after, now_ms) {
        Err(LookupError::Cursor) if id.is_none() => Ok(()),
        asked => asked.map(|_| ()),
    }
}

/// The page of the relays of the event of `head` at `at` that `filter` names (docs/spec/api.md#res-event-relays), at
/// most `limit` items after the cursor `after`, a `next` of an earlier page. A span back from `now_ms` as `at` is one
/// instant on every page: that of page 1. `NoRelay` for the URL of a relay that collect did not read up to then.
pub async fn event_relays(
    door: impl Into<Door<'_>>,
    head: &Head,
    at: Option<Time>,
    now_ms: i64,
    filter: &EventRelayFilter,
    limit: usize,
    after: Option<&str>,
) -> Result<EventRelaysDoc, LookupError> {
    let door = door.into();
    door.within(async {
        let reads = Reads::of(door).await?;
        let id = &head.doc.event.id;
        let link = page::link(id, filter, at).page(limit, after);
        let place = page::place(id, filter, at, after, now_ms)?;
        let [at] = place.at;
        let at_ms = at.map(|ms| i64::try_from(ms).unwrap_or(i64::MAX));
        let at_ms = reads.at(at_ms, now_ms).await?;
        let doc = page::relays(&reads, head, at_ms, filter, &place, limit).await?;
        Ok(EventRelaysDoc {
            links: link.into(),
            ..doc
        })
    })
    .await
}

/// The document of the relay of `url` (any address: an alias gives its own document, with no measurements) at
/// `now_ms`, the instant of the windows of its counts (docs/spec/api.md#res-relay), for an installation whose collect
/// is `collect`. A URL that the registry does not hold is `NoRelay`.
pub async fn relay(
    door: impl Into<Door<'_>>,
    url: &RelayUrl,
    collect: &Collect,
    now_ms: i64,
) -> Result<RelayDoc, LookupError> {
    let door = door.into();
    // On the heap: the reads of the whole document make a future of 16 KB, which every caller would hold.
    door.within(Box::pin(relay::relay(door, url, collect, now_ms, None)))
        .await
}

/// `relay` with the `collection` of the relay in `collections`.
pub async fn relay_with(
    door: impl Into<Door<'_>>,
    url: &RelayUrl,
    collect: &Collect,
    now_ms: i64,
    collections: &Collections,
) -> Result<RelayDoc, LookupError> {
    let door = door.into();
    let one = relay::relay(door, url, collect, now_ms, Some(collections));
    door.within(Box::pin(one)).await
}

/// The registry number of the relay of `url`, and whether `collect` reads it now; `None` for an alias, which has no
/// measurements.
pub async fn relay_id(
    door: impl Into<Door<'_>>,
    url: &RelayUrl,
    collect: &Collect,
) -> Result<Option<(u32, bool)>, LookupError> {
    let door = door.into();
    door.finds(url)?;
    let found = async { Ok(registry::found(door.store, url.as_str()).await?) };
    let relay = door.within(found).await?.ok_or(LookupError::NoRelay)?;
    if relay.state == RelayState::Alias {
        return Ok(None);
    }
    let is_collected = {
        let is_active = relay.state == RelayState::Active;
        collect.collects(&relay.url, relay.network.as_str(), is_active)
    };
    Ok(Some((relay.id, is_collected)))
}

/// The page of the relays of `filter` at `now_ms` (docs/spec/api.md#res-relays), at most `limit` items after the
/// cursor `after`, with `matching` and the registry `counts`.
pub async fn relays(
    door: impl Into<Door<'_>>,
    collect: &Collect,
    filter: &RelayFilter,
    limit: usize,
    after: Option<&str>,
    now_ms: i64,
) -> Result<RelaysDoc, LookupError> {
    let door = door.into();
    let page = relays::relays(door, collect, filter, limit, after, now_ms, None);
    door.within(page).await
}

/// `relays` with the fields of the record of each collected relay from `collections`, so the page can sort by them.
pub async fn relays_with(
    door: impl Into<Door<'_>>,
    collect: &Collect,
    filter: &RelayFilter,
    limit: usize,
    after: Option<&str>,
    now_ms: i64,
    collections: &Collections,
) -> Result<RelaysDoc, LookupError> {
    let door = door.into();
    let all = Some(collections);
    let page = relays::relays(door, collect, filter, limit, after, now_ms, all);
    door.within(page).await
}

/// The page of the candidate queue (`relay list --candidates`), in byte order of the URL: at most `limit` rows after
/// the cursor `after`, a `next` of an earlier page.
pub async fn candidates(
    store: &Store,
    limit: usize,
    after: Option<&str>,
) -> Result<Candidates, LookupError> {
    candidates::candidates(store, limit, after).await
}

/// The page of the checks of the relay of `url` (`-/checks`), newest first, at `now_ms`: a span of the window counts
/// back from it on page 1, and every later page has the window of page 1 (docs/spec/api.md#pagination).
pub async fn checks(
    door: impl Into<Door<'_>>,
    url: &RelayUrl,
    filter: &CheckFilter,
    limit: usize,
    after: Option<&str>,
    now_ms: i64,
) -> Result<ChecksDoc, LookupError> {
    let door = door.into();
    door.within(pages::checks(door, url, filter, limit, after, now_ms))
        .await
}

/// The number of relays of `filter` at `now_ms` per value of `by`, from the rows and by the rules of `relays`
/// (docs/spec/api.md#res-relays).
pub async fn relay_counts(
    door: impl Into<Door<'_>>,
    collect: &Collect,
    filter: &RelayFilter,
    by: RelaysBy,
    now_ms: i64,
) -> Result<RelayCountsDoc, LookupError> {
    let door = door.into();
    door.within(relays::relay_counts(door, collect, filter, by, now_ms))
        .await
}

/// The page of the versions of the NIP-11 document of the relay of `url` (`-/nip11`), the one it gave last first.
pub async fn nip11(
    door: impl Into<Door<'_>>,
    url: &RelayUrl,
    limit: usize,
    after: Option<&str>,
    now_ms: i64,
) -> Result<Nip11VersionsDoc, LookupError> {
    let door = door.into();
    door.within(nip11::page(door, url, limit, after, now_ms))
        .await
}

/// The version `sha256` of the NIP-11 document of the relay of `url`; `NotFound` when this relay never gave it.
pub async fn nip11_version(
    door: impl Into<Door<'_>>,
    url: &RelayUrl,
    sha256: [u8; 32],
) -> Result<Nip11VersionDoc, LookupError> {
    let door = door.into();
    door.within(nip11::one(door, url, sha256)).await
}

/// The page of the readings of the address of `url` (`-/readings`), newest first, with the window rule of `checks`.
pub async fn readings(
    door: impl Into<Door<'_>>,
    url: &RelayUrl,
    filter: &ReadingFilter,
    limit: usize,
    after: Option<&str>,
    now_ms: i64,
) -> Result<ReadingsDoc, LookupError> {
    let door = door.into();
    door.within(pages::readings(door, url, filter, limit, after, now_ms))
        .await
}

/// A body as `bb.event_by_id` gives it.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Body {
    id: String,
    pubkey: String,
    kind: u16,
    created_at: u64,
    tags: Vec<Vec<String>>,
    content: Option<String>,
    sig: Option<String>,
    level: String,
    /// Days since 1970-01-01.
    insert_day: u16,
}

/// The columns of `Body`, as every view of a body names them.
const BODY: &str =
    "id, pubkey, kind, created_at, tags, content, sig, toString(level) AS level, insert_day";

/// The same of a row of `event_found`, which has no marks: `bb.event_by_id` costs the plans of their reads too.
const FOUND: &str = "lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at, \
     e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content, \
     if(e.level = 'meta', NULL, lower(hex(e.sig))) AS sig, toString(e.level) AS level, toDate(e.insert_day) AS insert_day";

/// The bytes of one list of texts in a statement, whose text the engine takes up to 262,144 bytes (`max_query_size`).
const LIST_BYTES: usize = 196_608;

/// `texts` as lists that each fit in one statement: a literal takes two quotes, a comma and at most two bytes for each
/// byte of its text (an escape).
fn lists<'t>(texts: impl IntoIterator<Item = &'t str>) -> Vec<Vec<&'t str>> {
    let mut out: Vec<Vec<&str>> = Vec::new();
    let mut bytes = 0;
    for text in texts {
        let literal = 2 * text.len() + 3;
        match out.last_mut() {
            Some(list) if bytes + literal <= LIST_BYTES => {
                list.push(text);
                bytes += literal;
            }
            _ => {
                out.push(vec![text]);
                bytes = literal;
            }
        }
    }
    out
}

/// The reads of one lookup, in the database of the store: its views are `bb.*`, or `<database>.bb_*` in a test
/// database (`migrations::Target::statement`).
struct Reads<'s> {
    door: Door<'s>,
    target: Target,
}

impl<'s> Reads<'s> {
    async fn of(door: Door<'s>) -> Result<Reads<'s>, Error> {
        Ok(Reads {
            door,
            target: Target {
                database: door.store.database().await?.to_owned(),
            },
        })
    }

    /// `text` with the names of this database.
    fn sql(&self, text: &str) -> String {
        self.target.statement(text)
    }

    fn query(&self, text: &str) -> Read {
        self.door.clickhouse().query(&self.sql(text))
    }

    /// `at_ms`, else `as_of`: W of the newest `batch` row of collect. Before the first epoch of collect with a W (a
    /// record of imports alone) it is `now_ms`, the time of the caller: the default of docs/spec/cli.md#event is now,
    /// never 1970.
    async fn at(&self, at_ms: Option<i64>, now_ms: i64) -> Result<i64, Error> {
        match at_ms {
            Some(at) => Ok(at),
            None => Ok(self
                .door
                .store
                .w_ms()
                .await?
                .filter(|w| *w > 0)
                .unwrap_or(now_ms)),
        }
    }

    async fn as_of(&self) -> Result<i64, Error> {
        Ok(self.door.store.as_of_ms().await?.unwrap_or(0))
    }

    /// The instant of an answer (`Reads::at`), and the look at `id_index` before the reads through it.
    async fn start(&self, at_ms: Option<i64>, now_ms: i64) -> Result<(i64, Look), Error> {
        tokio::try_join!(
            self.at(at_ms, now_ms),
            self.door.store.look(Locator::IdIndex)
        )
    }

    /// `IndexIncomplete` unless a miss of the id `hex` in `id_index` since the look `before` proves that the record lacks the
    /// event (docs/spec/cli.md#exit-codes).
    async fn missed(&self, before: &Look, hex: &str) -> Result<(), LookupError> {
        let of = format!("id8 = substring(unhex('{hex}'), 1, 8)");
        Ok(self.lacks(before, &of).await??)
    }

    /// `Look::proves_absence` for what the reads since the look `before` missed; `of`: a condition over the columns of
    /// `by_arrival`.
    async fn lacks(&self, before: &Look, of: &str) -> Result<Result<(), Incomplete>, LookupError> {
        let found: bool = self
            .query(&before.unfinished(of))
            .fetch_one()
            .await
            .map_err(ch_error("read the epochs that are not done"))?;
        let later = self.door.store.look_again(before.locator).await?;
        Ok(before.proves_absence(&later, found))
    }

    /// The body of the id `hex` through `id_index`, after the look `before`.
    async fn by_id(&self, hex: &str, before: &Look) -> Result<Body, LookupError> {
        let found: Option<Body> = self
            .query(&format!(
                "SELECT {FOUND} FROM {} AS e",
                view("event_found", &[("id", &format!("'{hex}'"))])
            ))
            .fetch_optional()
            .await
            .map_err(ch_error("read the event by id"))?;
        match found {
            Some(body) => Ok(body),
            None => {
                self.missed(before, hex).await?;
                Err(LookupError::NotFound)
            }
        }
    }

    /// `IndexIncomplete` where the event of `head` has no sighting because `id_index` hides them. An address finds its body
    /// by the key of `events`, and the views its sightings and presence through `id_index`: only the row of the event there
    /// tells.
    async fn unseen(&self, head: &Head) -> Result<(), LookupError> {
        if head.plan != Plan::Address {
            return Ok(());
        }
        match self.by_id(&head.doc.event.id, &head.before).await {
            Ok(_) | Err(LookupError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The body of `id` from a read of `events` by `created_at` from `since`.
    async fn scan(&self, id: &EventId, since: u64) -> Result<Body, LookupError> {
        let hex = hex::encode(id.0);
        self.query(&format!(
            "SELECT {BODY} FROM bb.events WHERE created_at >= {since} AND id = '{hex}'"
        ))
        .fetch_optional()
        .await
        .map_err(ch_error("scan events for the id"))?
        .ok_or(LookupError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::{LIST_BYTES, lists};

    // Property: the lists hold every text once and in order, and a list ends only where the next literal would pass the
    // limit: two texts that fill it to the byte are one list, one character more makes two. Source of truth: the
    // length of the literals by hand, 2 x 49,150 + 3 + 2 x 49,151 + 3 = 196,608.
    #[test]
    fn lists_fill_a_statement() {
        assert!(lists([]).is_empty());
        let (a, b, long) = (
            "'".repeat(49_150),
            "'".repeat(49_151),
            "a".repeat(LIST_BYTES),
        );
        let (a, b, long) = (a.as_str(), b.as_str(), long.as_str());
        assert_eq!(lists([a, b]), [[a, b]]);
        assert_eq!(lists([b, b, a]), [vec![b], vec![b, a]]);
        assert_eq!(lists([long, a]), [[long], [a]]);
    }
}
