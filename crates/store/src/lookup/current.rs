//! The current version of a coordinate by the rule of docs/spec/data.md#current-state, read from the record. Every reader
//! that asks for an address gets it here: a filter with `coordinates`, the profile and the lists of an author. `latest` has
//! the current version of many for what a relay serves.

use std::collections::HashMap;
use std::fmt::Write as _;

use bigbrotr_core::EventId;
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use serde::Deserialize;

use super::evidence::DAY_MS;
use super::{Door, Limit, LookupError, Reads};
use crate::ch_error;
use crate::locator::{Locator, Look};

/// The most coordinates of one read of all their versions: each takes up to 700 bytes of the text of a statement, which the
/// engine takes up to 262,144 bytes long (`max_query_size`).
pub const AT_ONCE: usize = 200;
/// The rows of `events` for each address that cost less than the question whether `tags` has fewer (start value): a granule
/// in four parts.
const FEW: u64 = 1_024;
/// The most versions that serve holds of one read.
const PAGE: usize = 8_192;
/// The most arrivals of one statement: a key takes at most 99 bytes of its text.
const ARRIVALS: usize = 1_000;
/// A version whose `created_at` is more than this after its arrival does not compete.
pub(super) const FUTURE_MS: i128 = 86_400_000;
/// A text over this many bytes goes into a statement as its first bytes and its hash: it can be longer than a statement.
pub const WHOLE_TEXT: usize = 128;

/// The stored versions of one coordinate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Versions {
    pub stored: u64,
    /// `None` when none is stored, or none competes.
    pub current: Option<Version>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub created_at: u64,
    pub id: EventId,
}

/// What tells the versions of a coordinate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    /// The key of `events`, for a kind without addresses.
    Key,
    /// The same, and the `d` of each event there.
    Address,
}

/// The versions that a read found, and the rows that the engine read for them.
type Found = (HashMap<Key, Versions>, u64);

/// Kind, pubkey, and the hash of the `d`; zeros for a kind without addresses.
pub(super) type Key = (u16, [u8; 32], [u8; 32]);

#[derive(clickhouse::Row, Deserialize)]
struct Row {
    kind: u16,
    pubkey: [u8; 32],
    address: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    /// The first insert day of its body.
    day: u16,
    /// The stored versions of its coordinate.
    versions: u64,
}

/// The first of the sightings of one event, Unix ms.
#[derive(clickhouse::Row, Deserialize)]
struct Arrival {
    id: [u8; 32],
    ms: i64,
}

impl Row {
    /// The future rule. `arrival_ms`: the first of its sightings; with none it is the end of its insert day.
    fn competes(&self, arrival_ms: Option<i64>) -> bool {
        let arrival_ms = arrival_ms.unwrap_or((i64::from(self.day) + 1) * DAY_MS);
        i128::from(self.created_at) * 1_000 <= i128::from(arrival_ms) + FUTURE_MS
    }
}

pub(super) fn key(c: &Coordinate) -> Key {
    let has_address = c.kind.class() == Some(KindClass::Addressable);
    let address = match has_address {
        true => *blake3::hash(c.d.as_bytes()).as_bytes(),
        false => [0; 32],
    };
    (c.kind.0, c.pubkey.0, address)
}

pub(super) fn unhex(bytes: &[u8]) -> String {
    format!("unhex('{}')", hex::encode(bytes))
}

/// The hash that stands for a text in a statement, as `BLAKE3` of the engine gives it, lower-case hex.
pub fn text_hash(text: &[u8]) -> String {
    blake3::hash(text).to_hex().to_string()
}

/// The condition that `column`, the first of a key, is `text`: by its start, which the key reads, and by its hash where the
/// text is longer. `head`: the length of what comes before the part that a stranger wrote.
pub fn is_text(column: &str, text: &str, head: usize) -> String {
    match text.as_bytes().get(..head + WHOLE_TEXT) {
        Some(start) if start.len() < text.len() => format!(
            "startsWith({column}, {}) AND BLAKE3({column}) = unhex('{}')",
            unhex(start),
            text_hash(text.as_bytes())
        ),
        _ => format!("{column} = {}", unhex(text.as_bytes())),
    }
}

/// The values of `term` for `of`, each once.
pub(super) fn list(of: &[&Coordinate], term: impl Fn(&Coordinate) -> String) -> String {
    let mut terms: Vec<String> = of.iter().map(|c| term(c)).collect();
    terms.sort();
    terms.dedup();
    terms.join(", ")
}

/// The condition on `events` that its key reads.
pub(super) fn of_authors(of: &[&Coordinate]) -> String {
    let author = |c: &Coordinate| {
        let (pk4, pubkey) = (unhex(&c.pubkey.0[..4]), unhex(&c.pubkey.0));
        format!("({}, {pk4}, {pubkey})", c.kind.0)
    };
    format!("(kind, pk4, pubkey) IN ({})", list(of, author))
}

/// The read of the times that `locator` has for each of `of`: `by_author` for the kind, `tags` for the `d`.
fn times(locator: Locator, of: &[&Coordinate]) -> String {
    if locator == Locator::ByAuthor {
        return format!(
            "SELECT created_at FROM bigbrotr.by_author WHERE pk8 IN ({}) AND kind IN ({})",
            list(of, |c| unhex(&c.pubkey.0[..8])),
            list(of, |c| c.kind.0.to_string())
        );
    }
    let rows: Vec<String> = of
        .iter()
        .map(|c| {
            let (pk4, d) = (unhex(&c.pubkey.0[..4]), is_text("value", &c.d, 0));
            format!("(kind = {} AND pk4 = {pk4} AND {d})", c.kind.0)
        })
        .collect();
    format!(
        "SELECT created_at FROM bigbrotr.tags WHERE name = 'd' AND ({})",
        rows.join(" OR ")
    )
}

/// The versions `from` to `from + take` of each of `of`, the newest first, at equal `created_at` the lowest id first: all, or
/// those at the times of the condition `times`.
fn newest(
    of: &[&Coordinate],
    (by, times): (By, Option<&str>),
    until: Option<u64>,
    (from, take): (usize, usize),
) -> String {
    // the short columns first: they leave few rows whose tags are read
    let mut stored = of_authors(of);
    if let Some(until) = until {
        let _ = write!(stored, " AND created_at <= {until}");
    }
    let address = match by {
        By::Key => "toFixedString('', 32)",
        By::Address => "BLAKE3(arrayFirst(t -> t[1] = 'd', tags)[2])",
    };
    if let Some(times) = times {
        let _ = write!(stored, " AND {times}");
    }
    if by == By::Address {
        let of = list(of, |c| {
            let (kind, pubkey, address) = key(c);
            format!("({kind}, {}, {})", unhex(&pubkey), unhex(&address))
        });
        let _ = write!(stored, " AND (kind, pubkey, address) IN ({of})");
    }
    format!(
        "SELECT kind, pubkey, {address} AS address, created_at, id, min(insert_day) AS day, \
                count() OVER (PARTITION BY kind, pubkey, address) AS versions \
         FROM bigbrotr.events WHERE {stored} GROUP BY kind, pubkey, address, created_at, id \
         ORDER BY kind, pubkey, address, created_at DESC, id LIMIT {from}, {take} BY kind, pubkey, address"
    )
}

impl Door<'_> {
    /// The versions of each of `of`, at most `AT_ONCE`, in their order, and the rows that the engine read for them.
    pub async fn versions(self, of: &[Coordinate]) -> Result<(Vec<Versions>, u64), LookupError> {
        self.within(async { Reads::of(self).await?.versions(of, None).await })
            .await
    }
}

impl Reads<'_> {
    /// `Door::versions`; with `until` of the versions up to this `created_at` alone.
    ///
    /// An event with no `d` tag has the empty `d` and no row in `tags`, so no locator leads to it.
    pub(super) async fn versions(
        &self,
        of: &[Coordinate],
        until: Option<u64>,
    ) -> Result<(Vec<Versions>, u64), LookupError> {
        let (mut keys, mut empty, mut named) = (Vec::new(), Vec::new(), Vec::new());
        for c in of {
            match c.kind.class() {
                Some(KindClass::Addressable) if c.d.is_empty() => empty.push(c),
                Some(KindClass::Addressable) => named.push(c),
                _ => keys.push(c),
            }
        }
        let (mut found, mut read) = (HashMap::new(), 0);
        for (by, locator, of) in [
            (By::Key, Some(Locator::ByAuthor), keys),
            (By::Address, Some(Locator::Tags), named),
            (By::Address, None, empty),
        ] {
            if of.is_empty() {
                continue;
            }
            if let Some(locator) = locator {
                let found_at = Box::pin(self.by_times(&of, (by, locator), until));
                let (versions, rows) = found_at.await?;
                read += rows;
                if let Some(versions) = versions {
                    found.extend(versions);
                    continue;
                }
            }
            let (versions, rows) = self.newest(&of, (by, None), until).await?;
            read += rows;
            found.extend(versions);
        }
        let of = of.iter().map(|c| found.get(&key(c)).cloned());
        Ok((of.map(Option::unwrap_or_default).collect(), read))
    }

    /// The versions of `of` at the times that `locator` has, with the rows that were read; none where it can lack one or
    /// costs more.
    ///
    /// `events` has the time after the author, so a read that names none opens the parts of every month: 126 of them for
    /// the relay list of an author, and 16 at the times of its versions (measured). And one author can have millions of `d`
    /// tags of one kind, as a key that signs an assertion for each user.
    async fn by_times(
        &self,
        of: &[&Coordinate],
        (by, locator): (By, Locator),
        until: Option<u64>,
    ) -> Result<(Option<HashMap<Key, Versions>>, u64), LookupError> {
        let Some((before, times)) = self.times_of(of, locator, &of_authors(of)).await? else {
            return Ok((None, 0));
        };
        let (found, read) = self.newest(of, (by, Some(&times)), until).await?;
        Ok((self.is_whole(&before).await?.then_some(found), read))
    }

    /// The condition on `events` with the times that `locator` has for `of`, and the look before; none where it can lack one
    /// or costs more than the rows of `stored`, a condition on `events`. The locator can lack the rows of the epochs that are
    /// not acknowledged: their times come from `by_arrival`, which names each body before it is stored.
    pub(super) async fn times_of(
        &self,
        of: &[&Coordinate],
        locator: Locator,
        stored: &str,
    ) -> Result<Option<(Look, String)>, LookupError> {
        let before = self.door.store.look(locator).await?;
        if before.complete().is_err() || !self.is_least(of, locator, stored).await? {
            return Ok(None);
        }
        let author = |c: &Coordinate| format!("({}, {})", c.kind.0, unhex(&c.pubkey.0[..4]));
        let times = format!(
            "created_at IN ({} UNION ALL SELECT created_at FROM bigbrotr.by_arrival WHERE {} AND (kind, pk4) IN ({}))",
            times(locator, of),
            before.epochs(),
            list(of, author)
        );
        Ok(Some((before, times)))
    }

    /// Whether the times that were read since the look `before` are all.
    pub(super) async fn is_whole(&self, before: &Look) -> Result<bool, LookupError> {
        let later = self.door.store.look_again(before.locator).await?;
        Ok(before.proves_absence(&later, false).is_ok())
    }

    /// Whether the times of `locator` are the cheaper way to `of`. A row of `by_author` is two small columns, so all of an
    /// author with two million events take a third of the time of `events` (measured), if the user may read so many.
    /// In `tags` anybody can write events with the `d` of another author, and many share one, as `general` of NIP-38: those
    /// events never make the address of an author dearer than what the author wrote.
    async fn is_least(
        &self,
        of: &[&Coordinate],
        locator: Locator,
        stored: &str,
    ) -> Result<bool, LookupError> {
        if locator == Locator::ByAuthor {
            return Ok(self.estimate(&times(locator, of)).await? < u64::MAX);
        }
        let events = format!("SELECT created_at FROM bigbrotr.events WHERE {stored}");
        let events = self.estimate(&events).await?;
        let few = FEW.saturating_mul(of.len().try_into().unwrap_or(u64::MAX));
        Ok(events > few && self.estimate(&times(locator, of)).await? < events)
    }

    /// The rows that the engine takes for `sql`, `u64::MAX` where they are more than its user may read.
    async fn estimate(&self, sql: &str) -> Result<u64, LookupError> {
        let sql = format!("EXPLAIN ESTIMATE {sql}");
        // database, table, parts, rows, marks
        let read = self
            .query(&sql)
            .fetch_all::<(String, String, u64, u64, u64)>();
        match read.await {
            Ok(tables) => Ok(tables.iter().map(|t| t.3).sum()),
            Err(e) if Limit::of(&e) == Some(Limit::Rows) => Ok(u64::MAX),
            Err(e) => Err(ch_error("estimate the versions of a coordinate")(e).into()),
        }
    }

    /// The versions of each of `of`. The newest version is the current one but where it is dated ahead, which an author can do
    /// any number of times: then the next ones are read, each time more of them.
    async fn newest(
        &self,
        of: &[&Coordinate],
        by: (By, Option<&str>),
        until: Option<u64>,
    ) -> Result<Found, LookupError> {
        let (mut found, mut read) = (HashMap::<Key, Versions>::new(), 0);
        let mut open = of.to_vec();
        let (mut from, mut take) = (0, 1);
        while !open.is_empty() {
            let (page, rows) = self
                .query(&newest(&open, by, until, (from, take)))
                .fetch_counted::<Row>()
                .await
                .map_err(ch_error("read the versions of a coordinate"))?;
            read += rows;
            let mut arrivals: HashMap<[u8; 32], i64> = HashMap::new();
            for part in page.chunks(ARRIVALS) {
                let keys = part
                    .iter()
                    .map(|v| format!("({}, {})", v.created_at, unhex(&v.id)));
                let sql = format!(
                    "SELECT id, toUnixTimestamp64Milli(min(first).noticed_at) AS ms FROM bigbrotr.copy_changes \
                     WHERE (created_at, id) IN ({}) GROUP BY id",
                    keys.collect::<Vec<_>>().join(", ")
                );
                let (part, rows) = self
                    .query(&sql)
                    .fetch_counted::<Arrival>()
                    .await
                    .map_err(ch_error("read the arrival of each version"))?;
                arrivals.extend(part.into_iter().map(|a| (a.id, a.ms)));
                read += rows;
            }
            for v in page {
                let key = (v.kind, v.pubkey, v.address);
                let versions = found.entry(key).or_insert(Versions {
                    stored: v.versions,
                    current: None,
                });
                if versions.current.is_none() && v.competes(arrivals.get(&v.id).copied()) {
                    versions.current = Some(Version {
                        created_at: v.created_at,
                        id: EventId(v.id),
                    });
                }
            }
            from += take;
            let has_more = |v: &Versions| {
                v.current.is_none() && usize::try_from(v.stored).is_ok_and(|n| n > from)
            };
            open.retain(|c| found.get(&key(c)).is_some_and(has_more));
            take = (take * 16).min(PAGE / open.len().max(1)).max(1);
        }
        Ok((found, read))
    }
}
