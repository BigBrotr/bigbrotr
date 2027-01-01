//! The large contents of an archive (docs/spec/config.md#content-max): what a limit would have left out.

use bigbrotr_core::kinds::READABLE;

use crate::{Error, Store, ch_error};

/// The contents of an archive that are larger than a limit, of kinds that people do not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Large {
    pub events: u64,
    /// The bytes of them, compressed.
    pub bytes: u64,
}

/// The rows that `large` reads: the partitions with the most content, until they hold as many (start value).
const LARGE_ROWS: u64 = 50_000_000;

/// The contents above `most` bytes of kinds that people do not read, by the partitions of `events` with the most
/// content: their share there, before compression, of the content of every partition. `None` while no part of `events`
/// gives the size of its content, as ClickHouse has none for a compact part, below 10 MB.
pub async fn read(store: &Store, most: u32) -> Result<Option<Large>, Error> {
    let ch = store.clickhouse();
    let parts: Vec<(String, u64, u64)> = ch
        .query(
            "SELECT partition_id, sum(rows) AS n, sum(column_data_compressed_bytes) AS bytes FROM system.parts_columns \
             WHERE database = currentDatabase() AND table = 'events' AND active AND column = 'content' \
             GROUP BY partition_id HAVING bytes > 0 ORDER BY bytes DESC",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the content of the archive"))?;
    let mut rows = 0;
    let read: Vec<&(String, u64, u64)> = parts
        .iter()
        .take_while(|(_, n, _)| {
            let has_room = rows < LARGE_ROWS;
            rows += n;
            has_room
        })
        .collect();
    let of = |parts: &mut dyn Iterator<Item = &(String, u64, u64)>| -> u128 {
        parts.map(|(_, _, bytes)| u128::from(*bytes)).sum()
    };
    let (all, chosen) = (of(&mut parts.iter()), of(&mut read.iter().copied()));
    if chosen == 0 {
        return Ok(None);
    }
    let ids: Vec<&str> = read.iter().map(|(id, _, _)| id.as_str()).collect();
    let readable: Vec<u16> = READABLE.iter().map(|k| k.0).collect();
    let (events, large, content): (u64, u64, u64) = ch
        .query(
            "SELECT countIf(large), sumIf(content_len, large), sum(content_len) FROM ( \
               SELECT content_len, content_len > ? AND NOT has(?, kind) AS large FROM events \
               WHERE has(?, _partition_id) AND NOT (content = '' AND content_len > 0))",
        )
        .bind(most)
        .bind(readable)
        .bind(ids)
        .fetch_one()
        .await
        .map_err(ch_error("read the large contents of the archive"))?;
    let whole = |n: u64, of: u128| u64::try_from(u128::from(n) * all / of.max(1)).unwrap_or(n);
    Ok(Some(Large {
        events: whole(events, chosen),
        bytes: whole(large, u128::from(content)),
    }))
}
