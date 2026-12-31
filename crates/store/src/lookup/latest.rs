//! The current version of a coordinate now (docs/spec/data.md#current-state), for a reader that needs it of many and does not
//! count the versions: the table `current` has the answer up to its last closed day, and `events` what is stored since. So
//! a read does not grow with what the authors wrote before.

use std::collections::HashMap;
use std::fmt::Write as _;

use bigbrotr_core::EventId;
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use serde::Deserialize;

use super::current::{
    FUTURE_MS, Key, Version, WHOLE_TEXT, is_text, key, list, of_authors, unhex,
};
use super::evidence::DAY_MS;
use super::{Door, LookupError, Reads};
use crate::ch_error;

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

/// The read of the last closed insert day of the table `current`, 0 before the first one. The job puts the rows of a day in
/// place before it writes the day here, so a reader takes the day first and then the rows (`latest`).
pub const LAST_DAY: &str =
    "SELECT max(done_ins) FROM bigbrotr.derived_state FINAL WHERE tbl = 'current'";

/// The condition on the column `kind` that it has versions, as `Kind::has_versions`.
pub fn versioned(kind: &str) -> String {
    format!(
        "({kind} IN (0, 3) OR {kind} BETWEEN 10000 AND 19999 OR {kind} BETWEEN 30000 AND 39999)"
    )
}

/// The `d` of a row of `events`, whose columns come after `of`, an alias with its point.
pub fn d_of(of: &str) -> String {
    format!(
        "if({of}kind BETWEEN 30000 AND 39999, arrayFirst(t -> t[1] = 'd', {of}tags)[2], '')"
    )
}

/// What `latest` reads: conditions on the columns of a key.
pub struct Asked<'a> {
    /// On the kind.
    pub kinds: &'a str,
    /// On the kind, the author and the `d` of a row of the table `current`.
    pub closed: &'a str,
    /// The same of a row of `events`.
    pub stored: &'a str,
    /// The `d` of a row of `events` (`d_of`).
    pub d: &'a str,
}

/// The SQL of the current version now of each coordinate of `of`: `kind`, `pubkey`, `d`, and `w`, its `created_at` and the
/// bits of its id turned. `day`: the last closed day of the table `current` (`LAST_DAY`).
///
/// The engine knows the insert days of each part of `events`, so the parts of before `day` are not opened. A version that
/// was stored since arrived at most `LATE_S` before the end of `day`: the arrival is asked for later dates alone. One of an
/// import can have arrived long before: it competes until its own day is closed.
pub fn latest(day: u16, of: &Asked<'_>) -> String {
    let Asked {
        kinds,
        closed,
        stored,
        d,
    } = of;
    let since = format!("ins > {day} AND {}", versioned("kind"));
    let ahead = (u64::from(day) + 2) * 86_400 - LATE_S;
    format!(
        "SELECT kind, pubkey, d, max(w) AS w FROM (\
           SELECT kind, pubkey, d, w FROM bigbrotr.current WHERE {closed} \
           UNION ALL \
           SELECT e.kind, e.pubkey, e.d, (e.created_at, bitNot(e.id)) \
           FROM (SELECT kind, pubkey, {d} AS d, created_at, id, ins FROM bigbrotr.events \
                 WHERE {stored} AND {since}) AS e \
           LEFT JOIN (\
             SELECT created_at, id, toUnixTimestamp64Milli(min(first_seen)) AS ms FROM bigbrotr.sightings \
             WHERE (created_at, id) IN (\
               SELECT created_at, id FROM bigbrotr.events WHERE {kinds} AND {since} AND created_at > {ahead}) \
             GROUP BY created_at, id) AS a ON a.created_at = e.created_at AND a.id = e.id \
           WHERE e.created_at <= {ahead} \
              OR e.created_at <= intDiv(if(a.ms = 0, (toInt64(e.ins) + 1) * {DAY_MS}, a.ms) + {FUTURE_MS}, 1000)) \
         GROUP BY kind, pubkey, d"
    )
}

impl Door<'_> {
    /// The current version of each of `of`, at most `AT_ONCE`, in their order, and the rows that the engine read for them:
    /// that of `versions`, in one read that does not grow with what the authors wrote before the last closed day.
    pub async fn current(
        self,
        of: &[Coordinate],
    ) -> Result<(Vec<Option<Version>>, u64), LookupError> {
        self.within(async { Reads::of(self).await?.current(of).await })
            .await
    }
}

impl Reads<'_> {
    async fn current(
        &self,
        of: &[Coordinate],
    ) -> Result<(Vec<Option<Version>>, u64), LookupError> {
        if of.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let at = "read the current versions";
        let (day, read) = self
            .query(LAST_DAY)
            .fetch_counted::<u16>()
            .await
            .map_err(ch_error(at))?;
        let (mut keys, mut long) = (Vec::new(), Vec::new());
        for c in of {
            let (kind, pubkey) = (c.kind.0, unhex(&c.pubkey.0));
            match c.d.len() <= WHOLE_TEXT {
                true => keys.push(format!("({kind}, {pubkey}, {})", unhex(c.d.as_bytes()))),
                false => long.push(format!(
                    "(kind = {kind} AND pubkey = {pubkey} AND {})",
                    is_text("d", &c.d, 0)
                )),
            }
        }
        if !keys.is_empty() {
            long.push(format!("(kind, pubkey, d) IN ({})", keys.join(", ")));
        }
        let closed = format!("({})", long.join(" OR "));
        let of_all: Vec<&Coordinate> = of.iter().collect();
        let mut stored = of_authors(&of_all);
        let mut d = "''".to_owned();
        if of.iter().any(|c| c.kind.class() == Some(KindClass::Addressable)) {
            d = d_of("");
            let addresses = list(&of_all, |c| {
                let (kind, pubkey, _) = key(c);
                let address = unhex(blake3::hash(c.d.as_bytes()).as_bytes());
                format!("({kind}, {}, {address})", unhex(&pubkey))
            });
            let _ = write!(stored, " AND (kind, pubkey, BLAKE3({d})) IN ({addresses})");
        }
        let kinds = format!("kind IN ({})", list(&of_all, |c| c.kind.0.to_string()));
        let asked = Asked {
            kinds: &kinds,
            closed: &closed,
            stored: &stored,
            d: &d,
        };
        let sql = format!(
            "SELECT kind, pubkey, if(kind < 30000, toFixedString('', 32), BLAKE3(d)) AS address, \
                    w.1 AS created_at, bitNot(w.2) AS id FROM ({})",
            latest(day.first().copied().unwrap_or(0), &asked)
        );
        let (rows, of_versions) = self
            .query(&sql)
            .fetch_counted::<Latest>()
            .await
            .map_err(ch_error(at))?;
        let version = |v: Latest| {
            let version = Version {
                created_at: v.created_at,
                id: EventId(v.id),
            };
            ((v.kind, v.pubkey, v.address), version)
        };
        let found: HashMap<Key, Version> = rows.into_iter().map(version).collect();
        let current = of.iter().map(|c| found.get(&key(c)).copied());
        Ok((current.collect(), read + of_versions))
    }
}
