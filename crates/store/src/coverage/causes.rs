//! The events that no rule of the NIPs lets a relay drop (docs/spec/statistics.md#removal-causes), and the kinds that a relay
//! drops sooner than the rest: what tells the horizon of a kind from a few holes (docs/spec/data.md#transitions).

use std::collections::HashSet;

use bigbrotr_core::{EventId, Kind, RelayId};

use super::versions::AUTHORS;
use crate::{Error, Store, ch_error};

/// How many of some ids have no cause of their own on the relay with the URLs of the first parameter: the ids of the third
/// one, with the seconds of the second one.
/// `{of}` picks their authors by the key of `events`. `deletion` has the requests up to its last day, and the newer ones
/// come from the insert days after it, so one that came a minute ago counts. One to vanish that `deletion` does not have
/// yet counts for every relay: its scope needs the URL rules, and the next audit reads it there.
fn sql(of: &str) -> String {
    format!(
        "WITH
           (SELECT max(if(state = 'ok', done_ins, 0)) FROM derived_state FINAL WHERE tbl = 'deletion') AS done,
           ? AS urls,
           (SELECT groupArray((k, author, at, event, expires, coordinate)) FROM (
              SELECT kind AS k, pubkey AS author, created_at AS at, id AS event,
                     argMax(toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', tags)[2]), ver) AS expires,
                     argMax(if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], ''), ver) AS d,
                     if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999,
                        concat(toString(kind), ':', lower(hex(pubkey)), ':', d), '') AS coordinate
              FROM events WHERE ({of}) AND created_at IN ? AND id IN (SELECT toFixedString(unhex(arrayJoin(?)), 32))
              GROUP BY kind, pubkey, created_at, id)) AS asked,
           ids AS (SELECT substring(x.4, 1, 32) FROM (SELECT arrayJoin(asked) AS x)),
           coordinates AS (SELECT x.6 FROM (SELECT arrayJoin(asked) AS x) WHERE x.6 != ''),
           authors AS (SELECT x.2 FROM (SELECT arrayJoin(asked) AS x)),
           (SELECT groupArray((what, target, author, until)) FROM (
              SELECT toString(tk) AS what, target, author, max(del_ca) AS until FROM deletion
              WHERE tk = 'e' AND target IN ids OR tk = 'a' AND target IN coordinates
                 OR tk = 'v' AND target IN (SELECT substring(x.2, 1, 32) FROM (SELECT arrayJoin(asked) AS x))
                    AND (scope = '' OR hasAny(splitByChar(' ', scope), urls))
              GROUP BY what, target, author
              -- a scope can be as long as an event: a condition on it after the read holds fewer of them at once
              SETTINGS optimize_move_to_prewhere = 0
              UNION ALL
              SELECT r.1, r.2, pubkey, created_at
              FROM (SELECT DISTINCT kind, pubkey, created_at, tags FROM events
                    WHERE kind IN (5, 62) AND pubkey IN authors AND ins > done)
              ARRAY JOIN if(kind = 62, [('v', substring(pubkey, 1, 32))],
                            arrayMap(t -> if(t[1] = 'e', ('e', unhex(t[2])), ('a', t[2])),
                                     arrayFilter(t -> t[1] = 'a' OR t[1] = 'e' AND match(t[2], '^[0-9a-f]{{64}}$'),
                                                 tags))) AS r
              WHERE r.1 = 'v' OR r.1 = 'e' AND r.2 IN ids OR r.1 = 'a' AND r.2 IN coordinates)) AS requests
         SELECT count() FROM (SELECT arrayJoin(asked) AS e)
         WHERE e.1 != 62 AND NOT (e.5 > 0 AND e.5 * 1000 <= ?)
           AND NOT arrayExists(r -> r.3 = e.2 AND multiIf(
                 r.1 = 'e', e.1 != 5 AND r.2 = substring(e.4, 1, 32),
                 r.1 = 'a', r.2 = e.6 AND r.4 >= e.3,
                 r.4 >= e.3), requests)"
    )
}

impl Store {
    /// How many of `ids`, each with its `created_at`, `relay` had no cause of the NIPs to drop up to `ended_ms`, the end of
    /// the session that did not find them: no request of the author to delete it or to vanish from there, and no
    /// expiration that has passed. It stops at `enough`. An id
    /// whose body the record does not hold does not count, and neither does it look at the versions of an event
    /// (`newest_versions`).
    pub async fn unexplained(
        &self,
        relay: RelayId,
        ids: &[(u64, EventId)],
        ended_ms: i64,
        enough: usize,
    ) -> Result<usize, Error> {
        let at = "read the causes of the removals of a relay";
        let urls = Vec::from_iter(self.addresses(relay).await?.urls);
        let mut found = 0;
        // As many as the authors that a statement names, so each read is by the key.
        for ids in ids.chunks(AUTHORS) {
            if found >= enough {
                break;
            }
            let hex: Vec<String> = ids.iter().map(|(_, id)| hex::encode(id.0)).collect();
            let Some(of) = self.keys_of(&hex, "").await.map_err(ch_error(at))? else {
                continue;
            };
            let seconds: HashSet<u64> = ids.iter().map(|(at, _)| *at).collect();
            let count: u64 = self
                .clickhouse()
                .query(&sql(&of))
                .bind(&urls)
                .bind(Vec::from_iter(seconds))
                .bind(&hex)
                .bind(ended_ms)
                .fetch_one()
                .await
                .map_err(ch_error(at))?;
            found = usize::try_from(count).map_or(usize::MAX, |n| found.saturating_add(n));
        }
        Ok(found)
    }

    /// The kinds that `relay` drops sooner than the rest: an audit found a horizon of each alone.
    pub async fn kinds_with_a_horizon(&self, relay: RelayId) -> Result<HashSet<Kind>, Error> {
        let kinds: Vec<u16> = self
            .clickhouse()
            .query("SELECT DISTINCT assumeNotNull(kind) FROM retention WHERE relay = ? AND kind IS NOT NULL")
            .bind(relay.0)
            .fetch_all()
            .await
            .map_err(ch_error("read the kinds with a horizon on a relay"))?;
        Ok(kinds.into_iter().map(Kind).collect())
    }
}
