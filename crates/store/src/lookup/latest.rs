//! The current version of a coordinate now (docs/spec/data.md#current-state), for a reader that needs it of many and does not
//! count the versions: the table `current` has the answer up to its last closed day, and `events` what is stored since. So
//! a read does not grow with what the authors wrote before.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use bigbrotr_core::EventId;
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use serde::Deserialize;

use super::current::{FUTURE_MS, Key, Version, WHOLE_TEXT, is_text, key, list, of_authors, unhex};
use super::evidence::DAY_MS;
use super::{Door, LookupError, Reads};
use crate::ch_error;
use crate::locator::Locator;

/// The latest `created_at` with which a row of `events` competes whatever its arrival: a day after it. An epoch gives an
/// event its insert day at most an hour after the arrival (start value).
const SURE: &str = "(toUInt64(insert_day) + 1) * 86400 - 3600";

/// The best version of a coordinate that `best` or `latest` finds.
#[derive(clickhouse::Row, Deserialize)]
struct Best {
    kind: u16,
    pubkey: [u8; 32],
    address: [u8; 32],
    created_at: u64,
    id: [u8; 32],
    is_open: bool,
}

/// How many of the first ones of `of` one read takes, at least one: as many as the text of a statement has room for, which
/// the engine takes up to 262,144 bytes long (`max_query_size`).
pub fn at_once(of: &[Coordinate]) -> usize {
    let mut text = 0;
    let fits = |c: &&Coordinate| {
        // the key in `current` and in `events`; of an address also its hash and its rows in `tags` and `by_arrival`
        text += match c.kind.class() {
            Some(KindClass::Addressable) => 410 + 2 * is_text("value", &c.d, 0).len(),
            _ => 200,
        };
        text <= 250_000
    };
    of.iter().take_while(fits).count().max(1)
}

/// The condition on the column `kind` that it has versions, as `Kind::has_versions`.
pub fn versioned(kind: &str) -> String {
    format!(
        "({kind} IN (0, 3) OR {kind} BETWEEN 10000 AND 19999 OR {kind} BETWEEN 30000 AND 39999)"
    )
}

/// The `d` of a row of `events`, whose columns come after `of`, an alias with its point.
pub fn d_of(of: &str) -> String {
    format!("if({of}kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', {of}tags)[2], '')")
}

/// What `latest` reads: conditions on the columns of a key.
pub struct Keys<'a> {
    /// On the kind, the author and the `d` of a row of the table `current`.
    pub closed: &'a str,
    /// The same of a row of `events`.
    pub stored: &'a str,
    /// The `d` of a row of `events` (`d_of`).
    pub d: &'a str,
}

/// The SQL of the current version now of each coordinate of `of`: `kind`, `pubkey`, `d`, and `w`, its `created_at` and the
/// bits of its id turned. `day`: the last closed insert day of the table `current`, read before this: the job puts the rows
/// of a day in place and then writes the day.
///
/// The index `insert_day_mm` of `events` says which granules hold a later day, so no other is read. The arrival of a version is
/// asked only where it matters (`SURE`). One that arrived long before it was stored, by an import or by a start after a
/// crash that stored its body again, can compete until its insert day is closed.
pub fn latest(day: u16, of: &Keys<'_>) -> String {
    let Keys { closed, stored, d } = of;
    format!(
        "WITH since AS (\
           SELECT kind, pubkey, {d} AS d, created_at, id, insert_day FROM bigbrotr.events \
           WHERE {stored} AND insert_day > {day} AND {}\
         ), ahead AS (\
           SELECT created_at, id, insert_day FROM since WHERE created_at > {SURE}\
         ) \
         SELECT kind, pubkey, d, max(w) AS w FROM (\
           SELECT kind, pubkey, d, w FROM bigbrotr.current WHERE {closed} \
           UNION ALL \
           SELECT kind, pubkey, d, (created_at, bitNot(id)) FROM since WHERE (created_at, id) NOT IN (\
             SELECT created_at, id FROM (\
               SELECT created_at, id, NULL AS seen, (toInt64(insert_day) + 1) * {DAY_MS} AS stored FROM ahead \
               UNION ALL \
               SELECT created_at, id, toUnixTimestamp64Milli(min(first).noticed_at), NULL FROM bigbrotr.copy_changes \
               WHERE (created_at, id) IN (SELECT created_at, id FROM ahead) GROUP BY created_at, id) \
             GROUP BY created_at, id \
             HAVING created_at > intDiv(coalesce(min(seen), min(stored)) + {FUTURE_MS}, 1000))) \
         GROUP BY kind, pubkey, d",
        versioned("kind")
    )
}

/// The same without the versions whose arrival has to be known: `is_open` where one of them is newer than `w`, or is `w` with
/// its body stored again on a later day. It reads `events` once, where `latest` reads it again for each of its sets: a third
/// of the CPU time (measured with 1,800 parts of `events`).
fn best(day: u16, of: &Keys<'_>) -> String {
    let Keys { closed, stored, d } = of;
    format!(
        "SELECT kind, pubkey, d, maxIf(v, is_sure) AS w, maxIf(v, NOT is_sure) >= w AS is_open FROM (\
           SELECT kind, pubkey, d, w AS v, true AS is_sure FROM bigbrotr.current WHERE {closed} \
           UNION ALL \
           SELECT kind, pubkey, {d}, (created_at, bitNot(id)), created_at <= {SURE} \
           FROM bigbrotr.events WHERE {stored} AND insert_day > {day}) \
         GROUP BY kind, pubkey, d"
    )
}

impl Door<'_> {
    /// The current version of each of `of`, at most `at_once`, in their order, and the rows that the engine read for them:
    /// that of `versions`, in one read that does not grow with what the authors wrote up to `day` (`latest`).
    pub async fn current(
        self,
        day: u16,
        of: &[Coordinate],
    ) -> Result<(Vec<Option<Version>>, u64), LookupError> {
        self.within(async { Reads::of(self).await?.current_since(day, of).await })
            .await
    }
}

impl Reads<'_> {
    /// `Door::current`. Many can write the addresses of one author and kind, as a key that signs an assertion for each user
    /// each day, so `tags` leads to those that are asked. An event with no `d` tag has the empty `d` and no row there.
    async fn current_since(
        &self,
        day: u16,
        of: &[Coordinate],
    ) -> Result<(Vec<Option<Version>>, u64), LookupError> {
        let is_named =
            |c: &&Coordinate| c.kind.class() == Some(KindClass::Addressable) && !c.d.is_empty();
        let (named, others): (Vec<_>, Vec<_>) = of.iter().partition(is_named);
        let (mut found, mut read) = self.since(day, &others, None).await?;
        if !named.is_empty() {
            let stored = format!("{} AND insert_day > {day}", of_authors(&named));
            let times = Box::pin(self.times_of(&named, Locator::Tags, &stored)).await?;
            let at_times = times.as_ref().map(|(_, times)| times.as_str());
            let (mut versions, rows) = self.since(day, &named, at_times).await?;
            read += rows;
            if let Some((before, _)) = &times
                && !self.is_whole(before).await?
            {
                let (all, rows) = self.since(day, &named, None).await?;
                versions = all;
                read += rows;
            }
            found.extend(versions);
        }
        let current = of.iter().map(|c| found.get(&key(c)).copied());
        Ok((current.collect(), read))
    }

    /// The current version of each of `of` that has one, with those of `events` at the `times` alone, a condition.
    async fn since(
        &self,
        day: u16,
        of: &[&Coordinate],
        times: Option<&str>,
    ) -> Result<(HashMap<Key, Version>, u64), LookupError> {
        let (mut found, mut read) = (HashMap::new(), 0);
        let mut of = of.to_vec();
        // all of them, then those with a version dated ahead that can be the current one
        for sql in [best, latest_as_best] {
            if of.is_empty() {
                break;
            }
            let rows = self
                .query(&sql_of(day, &of, times, sql))
                .fetch_counted::<Best>()
                .await;
            let (rows, n) = rows.map_err(ch_error("read the current versions"))?;
            read += n;
            let mut open = HashSet::new();
            for v in rows {
                let key = (v.kind, v.pubkey, v.address);
                if v.is_open {
                    open.insert(key);
                } else {
                    let version = Version {
                        created_at: v.created_at,
                        id: EventId(v.id),
                    };
                    found.insert(key, version);
                }
            }
            of.retain(|c| open.contains(&key(c)));
        }
        Ok((found, read))
    }
}

/// `latest` with the columns of `best`.
fn latest_as_best(day: u16, of: &Keys<'_>) -> String {
    format!("SELECT *, false AS is_open FROM ({})", latest(day, of))
}

/// The read of the rows (`Best`) that `sql` makes for `of`.
fn sql_of(
    day: u16,
    of: &[&Coordinate],
    times: Option<&str>,
    sql: fn(u16, &Keys<'_>) -> String,
) -> String {
    let (mut keys, mut terms) = (Vec::new(), Vec::new());
    for c in of {
        let (kind, pubkey) = (c.kind.0, unhex(&c.pubkey.0));
        match c.d.len() <= WHOLE_TEXT {
            true => keys.push(format!("({kind}, {pubkey}, {})", unhex(c.d.as_bytes()))),
            false => terms.push(format!(
                "(kind = {kind} AND pubkey = {pubkey} AND {})",
                is_text("d", &c.d, 0)
            )),
        }
    }
    if !keys.is_empty() {
        terms.push(format!("(kind, pubkey, d) IN ({})", keys.join(", ")));
    }
    let mut stored = of_authors(of);
    if let Some(times) = times {
        let _ = write!(stored, " AND {times}");
    }
    let mut d = "''".to_owned();
    if of
        .iter()
        .any(|c| c.kind.class() == Some(KindClass::Addressable))
    {
        d = d_of("");
        let addresses = list(of, |c| {
            let (kind, pubkey, _) = key(c);
            let address = unhex(blake3::hash(c.d.as_bytes()).as_bytes());
            format!("({kind}, {}, {address})", unhex(&pubkey))
        });
        let _ = write!(stored, " AND (kind, pubkey, BLAKE3({d})) IN ({addresses})");
    }
    let keys = Keys {
        closed: &format!("({})", terms.join(" OR ")),
        stored: &stored,
        d: &d,
    };
    format!(
        "SELECT kind, pubkey, if(kind < 30000, toFixedString('', 32), BLAKE3(d)) AS address, \
                w.1 AS created_at, bitNot(w.2) AS id, is_open FROM ({})",
        sql(day, &keys)
    )
}
