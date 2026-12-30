//! `kind_lists` (docs/spec/data.md#small-record): the lists of kinds that live subscriptions name. A session row holds
//! the name of its list, and this table its kinds, so a reader tells "not asked" from "not there"
//! (docs/spec/collect.md#sessions). collect writes the rows of a list before a subscription names it.

use std::collections::HashMap;

use bigbrotr_core::policy::KindList;
use bigbrotr_core::{Kind, RelayId};
use serde::{Deserialize, Serialize};

use crate::{Error, Store, ch_error};

/// What every session of a relay asked that named a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The kinds that each of their lists has, ascending.
    pub kinds: Vec<Kind>,
    /// The lowest second that one of them asked: an event of another kind can be missing from here on.
    pub since: u64,
    /// Of its newest walk of joined kinds that has an end, when that did not read down to the bottom that it asked: the second
    /// down to which it read, and its `joined`.
    pub rest: Option<(u64, i64)>,
}

#[derive(clickhouse::Row, Serialize)]
struct Row<'a> {
    name: &'a str,
    kinds: Vec<u16>,
}

#[derive(clickhouse::Row, Deserialize)]
struct ListRow {
    name: String,
    kinds: Vec<u16>,
}

/// A list that sessions of a relay named, with the lowest second that one of them asked; and of the newest walk of joined
/// kinds of the relay that has an end whether it is not whole, the second down to which it read and its `joined`.
type AskedRow = (u32, String, u64, bool, u64, i64);

impl Store {
    /// The kinds with an event in the record, the one with the most rows first.
    pub async fn record_kinds(&self) -> Result<Vec<Kind>, Error> {
        let kinds: Vec<u16> = self
            .clickhouse()
            .query("SELECT kind FROM events GROUP BY kind ORDER BY count() DESC, kind")
            .fetch_all()
            .await
            .map_err(ch_error("read the kinds of the record"))?;
        Ok(kinds.into_iter().map(Kind).collect())
    }

    /// Per relay whose sessions named a list, what they all asked, but for a list that a whole walk of the kinds that joined
    /// one makes good (docs/spec/collect.md#joined-kinds): its sessions ended before the clock in the row of the walk, and
    /// the walk went down to the lowest second that they asked, or to `since`, below which nothing is asked. A list with
    /// no row here names no kind. An open session is not in it: its list is the one that the relay is asked now.
    pub async fn asked_kinds(&self, since: u64) -> Result<HashMap<RelayId, Asked>, Error> {
        let at = "read the kinds that each relay was asked";
        let lists = "SELECT name, kinds FROM kind_lists FINAL";
        let lists: Vec<ListRow> = self
            .clickhouse()
            .query(lists)
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        let lists: HashMap<String, Vec<u16>> =
            lists.into_iter().map(|l| (l.name, l.kinds)).collect();
        // The names alone: the kinds beside each relay and list are 3 KB each. `good`: the lowest bottom of the whole walks
        // whose clock is after the end of the list, from one pass down the ends; all walks of a relay beside each of its lists
        // would be the square of its days.
        let rows: Vec<AskedRow> = self
            .clickhouse()
            .query(
                "SELECT relay, listed, since, newest.2, newest.3, newest.4 FROM \
                   (SELECT relay, listed, since, newest, walk.2 AS bottom, min(bottom) OVER (PARTITION BY relay \
                      ORDER BY walk.1 DESC, bottom DESC NULLS FIRST ROWS UNBOUNDED PRECEDING) AS good FROM \
                   (WITH JSONExtractInt(filter, 'joined') AS joined, JSONExtractUInt(filter, 'read') AS read, \
                      JSONHas(filter, 'read') AS is_read, read > JSONExtractUInt(filter, 'since') AS is_cut \
                    SELECT relay, JSONExtractString(filter, 'listed') AS listed, \
                      min(if(method = 'live' OR NOT JSONHas(filter, 'since'), toUInt64(toUnixTimestamp(started)), \
                        JSONExtractUInt(filter, 'since'))) AS since, \
                      max(toUnixTimestamp64Milli(ended)) AS last, \
                      groupArrayIf((joined, toNullable(JSONExtractUInt(filter, 'since'))), is_read AND NOT is_cut) \
                        AS wholes, \
                      max(maxIf((id, toBool(is_cut), read, joined), is_read)) OVER (PARTITION BY relay) AS newest \
                    FROM sessions FINAL WHERE status != 'open' AND JSONHas(filter, 'listed') GROUP BY relay, listed) \
                    ARRAY JOIN arrayPushBack(wholes, (last, NULL)) AS walk) \
                 WHERE bottom IS NULL AND NOT ifNull(good <= greatest(since, ?), false) ORDER BY relay",
            )
            .bind(since)
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        let mut asked = HashMap::new();
        // Per kind, how many lists of the relay name it.
        let mut named = vec![0_usize; usize::from(u16::MAX) + 1];
        for of_relay in rows.chunk_by(|a, b| a.0 == b.0) {
            named.fill(0);
            for (_, list, ..) in of_relay {
                for kind in lists.get(list).into_iter().flatten() {
                    named[usize::from(*kind)] += 1;
                }
            }
            let every = |k: &u16| named[usize::from(*k)] == of_relay.len();
            let kinds = (0..=u16::MAX).filter(every).map(Kind).collect();
            let since = of_relay.iter().map(|(_, _, since, ..)| *since).min();
            if let (Some((relay, .., is_cut, to, joined)), Some(since)) = (of_relay.first(), since)
            {
                let rest = is_cut.then_some((*to, *joined));
                asked.insert(RelayId(*relay), Asked { kinds, since, rest });
            }
        }
        Ok(asked)
    }

    /// Inserts one row per list as the ClickHouse user of this store: `collect` for collect, which has `INSERT` on the
    /// record. A list written again is the same row.
    pub async fn log_kind_lists(&self, lists: &[&KindList]) -> Result<(), Error> {
        let at = "insert the kind_lists rows";
        let mut rows = Vec::with_capacity(lists.len());
        for list in lists {
            rows.push(Row {
                name: list.name(),
                kinds: list.kinds().iter().map(|k| k.0).collect(),
            });
        }
        self.clickhouse()
            .insert::<Row<'_>>("kind_lists", &rows.iter().collect::<Vec<_>>(), &[])
            .await
            .map_err(ch_error(at))
    }
}
