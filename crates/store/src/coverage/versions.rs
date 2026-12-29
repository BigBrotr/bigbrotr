//! Which versions of replaceable and addressable events no newer one replaced, as far as the record knows: the silence of
//! a relay says something of these alone (docs/spec/data.md#silence).

use std::collections::HashSet;

use bigbrotr_core::EventId;
use serde::Deserialize;

use crate::{Error, Store, ch_error};

/// The ids of one statement: 67 bytes of its text each, under the 256 KiB of `max_query_size`.
const IDS: usize = 1_000;
/// The most authors of a kind that a statement names, each a range of the key of `events`. More of them cost more to plan
/// than a read of the kinds in the months of the ids.
pub(super) const AUTHORS: usize = 200;

#[derive(clickhouse::Row, Deserialize)]
struct Id {
    id: [u8; 32],
}

/// Of the events of `keys`, each `(kind, created_at, id)`, those with no newer version. `{of}` picks their authors by the
/// key of `events`. `current` has the versions up to its last day, and the newer ones come from the insert days after it:
/// so a version that came a minute ago counts, and a table that is not built yet costs a longer read and no wrong answer.
/// A version dated more than a day after its arrival wins only alone (docs/spec/data.md#current-state).
fn sql(of: &str) -> String {
    format!(
        "WITH
           (SELECT max(if(state = 'ok', done_ins, 0)) FROM derived_state FINAL WHERE tbl = 'current') AS done,
           (SELECT groupArray((k, author, at, event, address, ahead)) FROM (
              SELECT kind AS k, pubkey AS author, created_at AS at, id AS event,
                     argMax(if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], ''), ver) AS address,
                     created_at > (toUInt64(min(ins)) + 2) * 86400 AS ahead
              FROM events WHERE ({of}) AND created_at IN ? AND id IN (SELECT toFixedString(unhex(arrayJoin(?)), 32))
              GROUP BY kind, pubkey, created_at, id)) AS asked,
           newest AS (
             SELECT kind, pubkey, address, max(version) AS winner FROM (
               SELECT kind, pubkey, d AS address, w AS version FROM current
               WHERE (kind, pubkey, d) IN (SELECT x.1, x.2, x.5 FROM (SELECT arrayJoin(asked) AS x))
               UNION ALL
               SELECT kind, pubkey, if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], ''), (created_at, bitNot(id))
               FROM events
               WHERE (kind, pubkey) IN (SELECT x.1, x.2 FROM (SELECT arrayJoin(asked) AS x))
                 AND ins > done AND created_at <= (toUInt64(ins) + 2) * 86400)
             GROUP BY kind, pubkey, address)
         SELECT v.4 AS id
         FROM (SELECT arrayJoin(asked) AS v, v.1 AS kind, v.2 AS pubkey, v.5 AS address) AS a
         LEFT JOIN newest AS n ON n.kind = a.kind AND n.pubkey = a.pubkey AND n.address = a.address
         WHERE if(v.6, n.winner.2 = toFixedString('', 32), NOT n.winner > (v.3, bitNot(v.4)))
         SETTINGS join_use_nulls = 0"
    )
}

impl Store {
    /// Those of `ids`, events of replaceable and addressable kinds with their `created_at`, that the record holds and
    /// knows no newer version of. A body that the record does not hold is of no known address, so it is not in the answer.
    pub async fn newest_versions(&self, ids: &[(u64, EventId)]) -> Result<HashSet<EventId>, Error> {
        let at = "read the versions of the ids of a relay";
        let mut newest = HashSet::new();
        for ids in ids.chunks(IDS) {
            let hex: Vec<String> = ids.iter().map(|(_, id)| hex::encode(id.0)).collect();
            let versions = "AND (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)";
            let Some(of) = self.keys_of(&hex, versions).await.map_err(ch_error(at))? else {
                continue;
            };
            let seconds: HashSet<u64> = ids.iter().map(|(at, _)| *at).collect();
            let rows: Vec<Id> = self
                .clickhouse()
                .query(&sql(&of))
                .bind(Vec::from_iter(seconds))
                .bind(&hex)
                .fetch_all()
                .await
                .map_err(ch_error(at))?;
            newest.extend(rows.into_iter().map(|r| EventId(r.id)));
        }
        Ok(newest)
    }

    /// The condition on the head of the key of `events` that holds the bodies of `ids`, in hex, `and` one more on their
    /// kinds: the locator gives the first bytes of the author, which the key starts with after the kind. `None`: the
    /// record has none of them.
    pub(super) async fn keys_of(
        &self,
        ids: &[String],
        and: &str,
    ) -> Result<Option<String>, clickhouse::error::Error> {
        let authors: Vec<(u16, String)> = self
            .clickhouse()
            .query(&format!(
                "SELECT DISTINCT kind, hex(pk4) FROM id_index \
                 WHERE id8 IN (SELECT toFixedString(unhex(substring(arrayJoin(?), 1, 16)), 8)) {and}"
            ))
            .bind(ids)
            .fetch_all()
            .await?;
        let of: Vec<String> = if authors.len() <= AUTHORS {
            let one = |(kind, pk4): &(u16, String)| {
                format!("kind = {kind} AND startsWith(pubkey, unhex('{pk4}'))")
            };
            authors.iter().map(one).collect()
        } else {
            let kinds: HashSet<u16> = authors.iter().map(|(kind, _)| *kind).collect();
            kinds.iter().map(|kind| format!("kind = {kind}")).collect()
        };
        Ok((!of.is_empty()).then(|| of.join(" OR ")))
    }
}
