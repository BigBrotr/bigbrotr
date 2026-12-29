//! The groups of `bb.sighting` that do not fit the memory of a reader (docs/spec/api.md#sql-streams). A statement holds them
//! in memory, and at half of its cap the engine writes them to the disk, which takes twice the CPU. In the order of the key
//! it holds a few of them only, but a range that fits then takes twice the CPU. So a statement is asked for its rows first.

use super::statement_error;
use crate::client::Client;
use crate::{Error, IN_ORDER};

/// Half of the memory of a statement holds one group of `sightings` for each so many bytes of the whole: the engine takes 80
/// bytes for each row that it groups, the first arrival and the relay in it (start value, measured on 26.8.73).
const ROW_BYTES: u64 = 170;

/// Whether the statement of `reader` with the text `canonical` reads so many rows that the groups of `bb.sighting` would go
/// to the disk. `false` for one that does not name it, and for one that the engine does not plan: its run says why.
pub(super) async fn spills(
    reader: &Client,
    canonical: &[u8],
    statement: &str,
) -> Result<bool, Error> {
    if !canonical.windows(NAME.len()).any(|name| name == NAME) {
        return Ok(false);
    }
    let cap: u64 = reader
        .query("SELECT toUInt64(getSetting('max_memory_usage'))")
        .fetch_one()
        .await
        .map_err(statement_error)?;
    Ok(is_over(reader, statement, cap / ROW_BYTES).await)
}

/// The view, and the table of the record behind it.
const NAME: &[u8] = b"sighting";

/// Whether `statement` reads more than `most` rows. The plan of the engine counts those of each table and of each
/// subquery, and refuses the statement before it reads one.
async fn is_over(reader: &Client, statement: &str, most: u64) -> bool {
    let plan = reader
        .clone()
        .with_setting("max_rows_to_read", most.max(1).to_string())
        .query_raw(&format!("EXPLAIN ESTIMATE {statement}"));
    matches!(
        plan.execute().await,
        Err(clickhouse::error::Error::BadResponse(text)) if text.contains("(TOO_MANY_ROWS)")
    )
}

/// The client of a statement whose groups do not fit: it holds them in the order of the key.
pub(super) fn in_order(reader: Client) -> Client {
    let settings = IN_ORDER.split(", ").filter_map(|s| s.split_once(" = "));
    settings.fold(reader, |reader, (name, value)| {
        reader.with_setting(name, value)
    })
}

#[cfg(test)]
mod tests {
    use super::{in_order, is_over};
    use crate::testkit::TempDb;

    /// The rows of a month in the test, and its cap in bytes that the engine keeps for the groups.
    const ROWS: u64 = 90_000;
    const GROUPS: u64 = 3_000_000;

    // Property: a question for a month of `bb.sighting` whose groups do not fit writes none of them to the disk, and has
    // the answer that it has without the settings, which writes them. A question for one day of the month has no need of
    // them, a heavy subquery has it, and a statement that is none is not said to be over. Source of truth: the rows written
    // here, and `ExternalAggregationWritePart` of `system.query_log`.
    #[tokio::test]
    async fn a_month_of_sightings_spills_nothing() {
        let db = TempDb::new().await;
        let run = async |sql: &str| db.clickhouse().query_raw(sql).execute().await.unwrap();
        // the user that loads the dictionary `canon`, which an installation has from `deploy/clickhouse/users.d`
        run("CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'").await;
        run(&format!(
            "GRANT SELECT ON {}.relay_canon TO canon_loader",
            db.name()
        ))
        .await;
        run("INSERT INTO relays (id, url, network, host) \
             SELECT number, concat('wss://r', toString(number), '.example'), 'clearnet', number FROM numbers(1, 50)")
        .await;
        for part in 0..3 {
            run(&format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT 1793491200 + cityHash64(n) % 2592000, SHA256(toString(n)), 1 + number % 50, 'live', 0, \
                        fromUnixTimestamp64Milli(toInt64(1793491200000 + number)), 20773, 1 \
                 FROM (SELECT number, intDiv(number, 3) + {part} AS n FROM numbers({}))",
                ROWS / 3
            ))
            .await;
        }
        let from = format!("{}.bb_sighting", db.name());
        let month = format!("SELECT relay, count() AS n FROM {from} GROUP BY relay ORDER BY relay");
        let day = "created_at BETWEEN 1793491200 AND 1793491200 + 86399";
        let one_day = format!("SELECT count() FROM {from} WHERE {day}");
        let subquery = format!("SELECT (SELECT uniqExact(relay) FROM {from})");
        let most = ROWS / 4;
        for (statement, over) in [
            (month.as_str(), true),
            (&one_day, false),
            (&subquery, true),
            ("SELECT count() FROM relays", false),
            ("SELECT nothing FROM nowhere", false),
            ("SET max_threads = 1", false),
        ] {
            assert_eq!(
                is_over(db.store().clickhouse(), statement, most).await,
                over,
                "{statement}"
            );
        }

        let capped = (db.store().clickhouse().clone())
            .with_setting("max_threads", "4")
            // the engine writes only groups that it has split in two levels, by default from 100,000 of a thread on
            .with_setting("group_by_two_level_threshold", "1000")
            // it looks at its memory after each block
            .with_setting("max_block_size", "8192")
            .with_setting("max_bytes_before_external_group_by", GROUPS.to_string());
        let mut found: Vec<(Vec<(String, u64)>, u64)> = Vec::new();
        for (name, reader) in [("memory", capped.clone()), ("order", in_order(capped))] {
            let id = format!("{}_{name}", db.name());
            let rows = reader.query(&month).with_setting("query_id", id.clone());
            let rows = rows.fetch_all().await.unwrap();
            let written = format!(
                "SELECT ProfileEvents['ExternalAggregationWritePart'] FROM system.query_log \
                 WHERE query_id = concat(?, '_{name}') AND type = 'QueryFinish'"
            );
            let log: Vec<u64> = db.query_log(&written, 1).await;
            found.push((rows, log[0]));
        }
        let [(plain, plain_wrote), (ordered, ordered_wrote)] = &found[..] else {
            panic!("two reads");
        };
        assert_eq!(plain, ordered);
        assert_eq!(plain.len(), 50);
        assert!(
            *plain_wrote > 0 && *ordered_wrote == 0,
            "{plain_wrote} {ordered_wrote}"
        );
    }
}
