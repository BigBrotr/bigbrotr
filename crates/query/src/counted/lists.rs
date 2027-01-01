//! What the nights counted of the newest relay list (kind 10002) of each pubkey: the relays that it names, and where the events of
//! its author are.

use std::collections::HashMap;

use super::Night;
use crate::ReadError;
use crate::reader::Reader;

/// The number that the count gives to all relays that nobody knows here.
const UNKNOWN: u32 = u32::MAX;

/// Pubkeys whose list names something, and those that name it for writing.
pub(crate) type Named = (u64, u64);

/// The newest lists, by the relays in each and by each relay.
#[derive(Debug, Default)]
pub(crate) struct RelayLists {
    /// By the number of relays in the list.
    pub(crate) sizes: Vec<(u32, Named)>,
    /// The most named first.
    pub(crate) relays: Vec<(u32, Named)>,
    /// With a relay that is not known here.
    pub(crate) unknown: Option<Named>,
    /// Of the events of 30 days whose pubkey names a relay for writing: all of the sample, and those found there. By the
    /// number of the relay; 0: on any of the list.
    pub(crate) on_lists: HashMap<u32, (u64, u64)>,
}

impl RelayLists {
    pub(crate) fn all(&self) -> Named {
        let of = self.sizes.iter().map(|(_, named)| *named);
        of.fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1))
    }
}

impl Night {
    pub(crate) async fn relay_lists(&self, db: Reader<'_>) -> Result<RelayLists, ReadError> {
        let of = |columns: &str, table: &str, order: &str| {
            format!(
                "SELECT {columns} FROM bigbrotr.{table} WHERE {} GROUP BY {order}",
                self.of_30_days()
            )
        };
        let sql = of(
            "relay_id, relays, toUInt64(sum(pubkeys)) AS n, toUInt64(greatest(sum(writes), 0))",
            "relay_lists",
            "relay_id, relays HAVING sum(pubkeys) > 0 ORDER BY relays, n DESC, relay_id",
        );
        let named: Vec<(u32, u32, u64, u64)> = db.rows("the relay lists", &sql).await?;
        let sql = of(
            "relay_id, toUInt64(sum(events)), toUInt64(greatest(sum(found), 0))",
            "events_on_lists",
            "relay_id HAVING sum(events) > 0",
        );
        let found: Vec<(u32, u64, u64)> = db.rows("the events on the lists", &sql).await?;
        let mut lists = RelayLists::default();
        for (relay, relays, pubkeys, writes) in named {
            match relay {
                0 => lists.sizes.push((relays, (pubkeys, writes))),
                UNKNOWN => lists.unknown = Some((pubkeys, writes)),
                relay => lists.relays.push((relay, (pubkeys, writes))),
            }
        }
        let found = found.into_iter();
        lists.on_lists = found.map(|(id, all, found)| (id, (all, found))).collect();
        Ok(lists)
    }

    /// The pubkeys with a relay list, at the end of each month and now.
    pub(crate) async fn with_a_list(&self, db: Reader<'_>) -> Result<Vec<(u32, u64)>, ReadError> {
        let sql = format!(
            "SELECT month, toUInt64(sum(pubkeys)) FROM bigbrotr.relay_lists WHERE {} AND relay_id = 0 \
             GROUP BY month HAVING sum(pubkeys) > 0 ORDER BY month",
            self.all()
        );
        db.rows("pubkeys with a relay list", &sql).await
    }

    /// The pubkeys whose list names each relay. `None`: there is no list, so nothing is said of any relay; one that is not
    /// there is named by nobody.
    pub(crate) async fn named_by(
        &self,
        db: Reader<'_>,
    ) -> Result<Option<HashMap<u32, u64>>, ReadError> {
        let sql = format!(
            "SELECT relay_id, toUInt64(sum(pubkeys)) FROM bigbrotr.relay_lists WHERE {} \
             GROUP BY relay_id HAVING sum(pubkeys) > 0",
            self.of_30_days()
        );
        let rows: Vec<(u32, u64)> = db.rows("the relays of the lists", &sql).await?;
        Ok((!rows.is_empty()).then(|| rows.into_iter().collect()))
    }
}
