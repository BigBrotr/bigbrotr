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

/// The record of a collect that has asked both relays all above `top`: an `ok` session of each holds the rest up to
/// now, so history goes on below `top` and no revisit is due.
pub(crate) async fn read_down_to(db: &TempDb, relays: &[u32], top: u64) {
    for (&relay, method) in relays.iter().zip(["neg", "req"]) {
        let id: i64 = db
            .postgres()
            .query_one("SELECT nextval('session_id')", &[])
            .await
            .unwrap()
            .get(0);
        db.clickhouse()
            .query(
                "INSERT INTO sessions (id, relay, method, t_from, t_to, started, ended, status) \
                 SELECT ? * 1000, ?, ?, ?, toUnixTimestamp(now()), now(), now(), 'ok'",
            )
            .bind(id)
            .bind(relay)
            .bind(method)
            .bind(top)
            .execute()
            .await
            .unwrap();
    }
}
