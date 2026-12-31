//! A history that collect reads in one session for each relay.

use bigbrotr_store::testkit::TempDb;

/// Two days of the month before this one: their first second, and its date. They lie in one month on every date, so
/// history asks them in one session of the same requests: over a border of two months the second session starts at a
/// later step of the plan, up to 30 s after the first ends.
pub(crate) async fn days_of_last_month(db: &TempDb) -> (u64, String) {
    db.clickhouse()
        .query(
            "SELECT toUInt64(toUnixTimestamp(toDateTime(day, 'UTC'))), toString(day) \
             FROM (SELECT toStartOfMonth(now('UTC')) - 20 AS day)",
        )
        .fetch_one()
        .await
        .unwrap()
}
