//! The key reads of the relays (docs/spec/api.md#query-core): one relay, the relay list, and the checks and readings of a
//! relay, from the registry and the census rows, as the ClickHouse user of the store and with the limits of the request
//! (`Door`). Beside them the current version of a coordinate, and the addresses of the relay counts (`address_counts`).

mod addresses;
mod candidates;
mod check;
mod choice;
mod collection;
mod current;
pub(crate) mod cursor;
mod door;
mod evidence;
mod heard;
mod latest;
mod nip11;
mod others;
mod pages;
pub(crate) mod registry;
mod relay;
mod relays;

use std::fmt;

use bigbrotr_core::EventId;
pub use bigbrotr_core::doc::RelayScope as Scope;
use bigbrotr_core::doc::{
    ChecksDoc, Nip11VersionDoc, Nip11VersionsDoc, ReadingsDoc, RelayCountsDoc, RelayDoc,
    RelayState, RelaysBy, RelaysDoc,
};
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::url::RelayUrl;

use crate::locator::Incomplete;
use crate::migrations::Target;
use crate::reading::Read;
use crate::{Error, Store};
#[cfg(feature = "testkit")]
use crate::{ch_error, locator::Locator};

pub use addresses::{AddressCount, address_counts};
pub(crate) use candidates::DOCUMENT as CANDIDATES;
pub use candidates::{Candidate, Candidates, last_tries, one as candidate};
pub use check::by_hand as checks_by_hand;
pub use collection::{Collections, Part};
pub use current::{AT_ONCE, Version, Versions, WHOLE_TEXT, is_text, text_hash};
pub use cursor::RelayPlace;
pub use door::{Door, Limit, Limits};
pub use evidence::{LimitedCount, limited_rounds};
pub use heard::{LiveReading, heard};
pub use latest::{Keys, at_once, d_of, latest, versioned};
pub use pages::{CheckFilter, ReadingFilter};
pub use registry::{
    Address, Collect, Log, Registered, Relays, addresses, all as registered, excluded,
    one as registered_one, silent, starting,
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
    /// No row in an `ids` that can lack that of a stored event: the record may hold the event
    /// (`503 index-incomplete`, docs/spec/api.md#read-paths).
    IndexIncomplete(Incomplete),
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
            LookupError::Cursor | LookupError::NoCursor => 2,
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

    async fn as_of(&self) -> Result<i64, Error> {
        Ok(self.door.store.as_of_ms().await?.unwrap_or(0))
    }
}

/// `Ok` for an event that `ids` finds, `IndexIncomplete` where it can lack its row, else `NotFound`: the rule of each read
/// by an id, for the tests that break an engine.
#[cfg(feature = "testkit")]
pub async fn find(store: &Store, id: &EventId) -> Result<(), LookupError> {
    let reads = Reads::of(store.into()).await?;
    let before = store.look(Locator::Ids).await?;
    let id8 = format!("id8 = unhex('{}')", hex::encode(&id.0[..8]));
    let place = format!(
        "SELECT count() > 0 FROM bigbrotr.events WHERE id = unhex('{}') \
         AND (kind, created_at) IN (SELECT kind, created_at FROM bigbrotr.ids WHERE {id8})",
        hex::encode(id.0)
    );
    let is = async |sql: &str| -> Result<bool, LookupError> {
        let read = reads.query(sql).fetch_one().await;
        Ok(read.map_err(ch_error("read the place of an event"))?)
    };
    if is(&place).await? {
        return Ok(());
    }
    let is_open = is(&before.unfinished(&id8)).await?;
    before.proves_absence(&store.look_again(Locator::Ids).await?, is_open)?;
    Err(LookupError::NotFound)
}
