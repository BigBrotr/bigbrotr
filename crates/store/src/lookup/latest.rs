//! The current version of a coordinate now (docs/spec/data.md#current-state), for a reader that needs it of many and does not
//! count the versions: the table `current` has the answer up to its last closed day, and `events` what is stored since. So
//! a read does not grow with what the authors wrote before.

use std::collections::HashMap;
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

/// The longest time from the arrival of an event to the end of its epoch (start value), which gives it its insert day.
const LATE_S: u64 = 3_600;

/// A row of `latest`.
#[derive(clickhouse::Row, Deserialize)]
struct Latest {
    kind: u16,
    pubkey: [u8; 32],
    address: [u8; 32],
    created_at: u64,
    id: [u8; 32],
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
/// The index `ins_mm` of `events` says which granules hold a later day, so no other is read. A version arrived at most `LATE_S` before its insert day, so its arrival matters only for a `created_at` near the end of that day or after it.
/// One that arrived long before it was stored, by an import or by a start after a crash that stored its body again, can
/// compete until its insert day is closed.
pub fn latest(day: u16, of: &Keys<'_>) -> String {
    let Keys { closed, stored, d } = of;
    format!(
        "WITH since AS (\
           SELECT kind, pubkey, {d} AS d, created_at, id, ins FROM bigbrotr.events \
           WHERE {stored} AND ins > {day} AND {}\
         ), ahead AS (\
           SELECT created_at, id, ins FROM since WHERE created_at > (toUInt64(ins) + 1) * 86400 - {LATE_S}\
         ) \
         SELECT kind, pubkey, d, max(w) AS w FROM (\
           SELECT kind, pubkey, d, w FROM bigbrotr.current WHERE {closed} \
           UNION ALL \
           SELECT kind, pubkey, d, (created_at, bitNot(id)) FROM since WHERE (created_at, id) NOT IN (\
             SELECT created_at, id FROM (\
               SELECT created_at, id, NULL AS seen, (toInt64(ins) + 1) * {DAY_MS} AS stored FROM ahead \
               UNION ALL \
               SELECT created_at, id, toUnixTimestamp64Milli(first_seen), NULL FROM bigbrotr.sightings \
               WHERE (created_at, id) IN (SELECT created_at, id FROM ahead)) \
             GROUP BY created_at, id \
             HAVING created_at > intDiv(coalesce(min(seen), min(stored)) + {FUTURE_MS}, 1000))) \
         GROUP BY kind, pubkey, d",
        versioned("kind")
    )
}

impl Door<'_> {
    /// The current version of each of `of`, at most `AT_ONCE`, in their order, and the rows that the engine read for them:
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
            let stored = format!("{} AND ins > {day}", of_authors(&named));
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
        if of.is_empty() {
            return Ok((HashMap::new(), 0));
        }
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
        let asked = Keys {
            closed: &format!("({})", terms.join(" OR ")),
            stored: &stored,
            d: &d,
        };
        let sql = format!(
            "SELECT kind, pubkey, if(kind < 30000, toFixedString('', 32), BLAKE3(d)) AS address, \
                    w.1 AS created_at, bitNot(w.2) AS id FROM ({})",
            latest(day, &asked)
        );
        let (rows, read) = self
            .query(&sql)
            .fetch_counted::<Latest>()
            .await
            .map_err(ch_error("read the current versions"))?;
        let version = |v: Latest| {
            let version = Version {
                created_at: v.created_at,
                id: EventId(v.id),
            };
            ((v.kind, v.pubkey, v.address), version)
        };
        Ok((rows.into_iter().map(version).collect(), read))
    }
}
