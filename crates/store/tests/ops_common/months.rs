//! A record of four months, 2024-11 to 2025-02, and the prune that drops the first two.

use bigbrotr_core::{Event, RelayId};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::ops::prune::{self, History, Month, PruneDoc};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};

use super::record;

/// The month of `--before` in these tests.
pub(crate) const M: &str = "2025-01";

pub(crate) fn month(text: &str) -> Month {
    Month::parse(text).unwrap()
}

/// The first second of `M`.
pub(crate) fn m_start() -> u64 {
    month(M).start_s()
}

/// Five events at second 1,000 of each month of 2024-11 to 2025-02, and one at each side of the start of `M`: the last
/// second of 2024-12 and the first of 2025-01.
pub(crate) fn events() -> Vec<Event> {
    let mut out = Vec::new();
    for m in ["2024-11", "2024-12", "2025-01", "2025-02"] {
        out.extend(synthetic_at(5, month(m).start_s() + 1_000));
    }
    out.extend(synthetic_at(1, m_start() - 1));
    out.extend(synthetic_at(1, m_start()));
    out
}

/// A record of `events()` as collect writes it, and two `samples` rows asked in each month of 2024-11 to 2025-02.
pub(crate) async fn setup() -> (TempDb, Vec<Event>, Vec<RelayId>) {
    setup_in(TempDb::new().await).await
}

/// The record of `setup` in the migrated pair `db`.
pub(crate) async fn setup_in(db: TempDb) -> (TempDb, Vec<Event>, Vec<RelayId>) {
    let events = events();
    let (relays, _) = record(&db, &events).await;
    for (i, m) in ["2024-11", "2024-12", "2025-01", "2025-02"]
        .iter()
        .enumerate()
    {
        let asked_ms = (month(m).start_s() + 3_600) * 1_000;
        for j in 0..2u64 {
            let e = &events[i * 5];
            db.clickhouse()
                .query(
                    "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
                     SELECT 1, ?, unhex(?), ?, ?, 'known', 'served', fromUnixTimestamp64Milli(?), 20797",
                )
                .bind(j + 1)
                .bind(hex::encode(e.id.0))
                .bind(e.created_at)
                .bind(e.kind.0)
                .bind(i64::try_from(asked_ms).unwrap() + i64::try_from(j).unwrap())
                .execute()
                .await
                .unwrap();
        }
    }
    (db, events, relays)
}

/// The prune of the tests: `--before M --confirm=M` with live only.
pub(crate) async fn prune_m(store: &Store) -> Result<PruneDoc, Error> {
    prune::before(store, month(M), History::LiveOnly, Some(M), false).await
}
