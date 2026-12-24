use std::num::NonZeroU16;

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{Hot, Lane};
use tokio_postgres::Client;

use crate::chain_common::*;

/// The key of the lock `epoch_number` as docs/spec/data.md#postgresql names it: "bbepochn".
const EPOCH_NUMBER: i64 = 0x6262_6570_6f63_686e;

pub(crate) async fn session(db: &TempDb) -> Client {
    let (client, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

const LIVE: BodyWriter = BodyWriter::Collect(Lane::Live);
const BULK: BodyWriter = BodyWriter::Collect(Lane::Bulk);

fn of_run(n: u16) -> BodyWriter {
    BodyWriter::Import(NonZeroU16::new(n).unwrap())
}

/// The rows of `open_epoch`, by number.
pub(crate) async fn open_rows(db: &TempDb) -> Vec<(i64, String)> {
    db.postgres()
        .query("SELECT epoch, writer FROM open_epoch ORDER BY epoch", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// The highest number of `batch` and `open_epoch`.
async fn highest(db: &TempDb) -> i64 {
    pg_count(
        db,
        "SELECT max(epoch) FROM (SELECT epoch FROM batch UNION ALL SELECT epoch FROM open_epoch) AS n",
    )
    .await
}

/// Acknowledges the open number `epoch`: its `batch` row for its `open_epoch` row.
async fn acknowledge(db: &TempDb, epoch: i64) {
    db.postgres()
        .batch_execute(&format!(
            "BEGIN; INSERT INTO batch SELECT epoch, writer, 'epoch', 0, 0, 0 FROM open_epoch WHERE epoch = {epoch}; \
             DELETE FROM open_epoch WHERE epoch = {epoch}; COMMIT"
        ))
        .await
        .unwrap();
}

// Property: the two lanes of collect and an import that take numbers in turn, the clock of the import behind and going
// back, get numbers that rise: each is above every `batch` and `open_epoch` number of that moment, and is the seal time
// when that is above them. A take of a lane leaves the rows of the other lane and of the import, and no older row of its
// own. A take that starts while another
// session holds the lock `epoch_number` reads the row that this session commits. A take that PostgreSQL refuses (no
// right to insert) leaves no row and gives no number, and the next one goes on. Source of truth: the clocks written
// here, and both tables read by SQL before and after each take.
#[tokio::test]
async fn numbers_rise_across_writers() {
    let db = TempDb::new().await;
    let (live, bulk) = (session(&db).await, session(&db).await);
    let import = session(&db).await;
    let run = of_run(7);
    assert_eq!(
        open_epoch::take(&live, LIVE, 1_000, &[]).await.unwrap(),
        1_000
    );
    // (the writer, its seal time, the number, the open row that is acknowledged after the take)
    let takes = [
        (run, 400, 1_001, None),
        // The epoch in flight of the live lane stays beside it.
        (BULK, 1_001, 1_002, None),
        // A lane holds one epoch: the row 1,000 of its own goes, that of the other lane stays.
        (LIVE, 3_000, 3_000, Some(3_000)),
        (run, 390, 3_001, Some(1_001)),
        (run, 5_000, 5_000, None),
        (LIVE, 3_002, 5_001, Some(5_001)),
        // The same millisecond as an acknowledged epoch, and as an open one.
        (LIVE, 5_001, 5_002, None),
        (BULK, 5_002, 5_003, None),
        (run, 5_002, 5_004, None),
        (run, i64::MIN, 5_005, None),
    ];
    let mut open = vec![(1_000, "live".to_owned())];
    for (writer, sealed, want, acked) in takes {
        let before = highest(&db).await;
        let client = match writer {
            BodyWriter::Collect(lane) => {
                open.retain(|(_, w)| w != lane.as_str());
                if lane == Lane::Live { &live } else { &bulk }
            }
            BodyWriter::Import(_) => &import,
        };
        let number = open_epoch::take(client, writer, sealed, &[]).await.unwrap();
        assert_eq!(number, want, "{writer} at {sealed}");
        let number = i64::try_from(number).unwrap();
        assert!(number > before, "{number} after {before}");
        open.push((number, writer.to_string()));
        assert_eq!(open_rows(&db).await, open);
        if let Some(epoch) = acked {
            acknowledge(&db, epoch).await;
            open.retain(|(e, _)| *e != epoch);
        }
    }

    // The take waits for the holder of the lock, and reads what it committed.
    let holder = session(&db).await;
    holder
        .batch_execute(&format!(
            "BEGIN; SELECT pg_advisory_xact_lock({EPOCH_NUMBER}); INSERT INTO open_epoch VALUES (9000, 'import:8')"
        ))
        .await
        .unwrap();
    let waiting = tokio::spawn(async move { open_epoch::take(&import, run, 6_000, &[]).await });
    let not_granted = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                       AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    while pg_count(&db, not_granted).await == 0 {
        assert!(!waiting.is_finished(), "{:?}", waiting.await);
    }
    holder.batch_execute("COMMIT").await.unwrap();
    assert_eq!(waiting.await.unwrap().unwrap(), 9_001);

    let before = open_rows(&db).await;
    db.refuse_insert_postgres("open_epoch").await;
    let client = session(&db).await;
    let refused = open_epoch::take(&client, LIVE, 20_000, &[]).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(open_rows(&db).await, before);
    db.allow_insert_postgres("open_epoch").await;
    assert_eq!(
        open_epoch::take(&session(&db).await, LIVE, 20_000, &[])
            .await
            .unwrap(),
        20_000
    );
}

// Property: a database with no row gives the first epoch its seal time, or 1 for a clock at or before 1970, never 0.
// Source of truth: docs/spec/flow.md#epoch-number, rule 1, by hand.
#[tokio::test]
async fn first_number_of_an_empty_database() {
    for (sealed, want) in [(1_796_812_938_212, 1_796_812_938_212), (0, 1), (-5, 1)] {
        let db = TempDb::new().await;
        assert_eq!(
            open_epoch::take(db.postgres(), LIVE, sealed, &[])
                .await
                .unwrap(),
            want
        );
    }
}

// Property: the end of the walk is the smaller of the highest acknowledged number and the lowest open number minus 1,
// none before the first acknowledged epoch, whoever wrote the rows: an epoch of the live lane acknowledged while a
// longer one of the bulk lane is open holds the walk below the open one. W is that of the live lane alone. Source of
// truth: docs/spec/flow.md#epoch-number, rule 4, and docs/spec/flow.md#lanes, by hand per case.
#[tokio::test]
async fn end_of_walk() {
    let db = TempDb::new().await;
    // (the acknowledged numbers, the open ones, the end of the walk)
    let cases: [(&[i64], &[i64], Option<u64>); 9] = [
        (&[], &[], None),
        (&[], &[7], None),
        (&[10], &[], Some(10)),
        (&[10, 20, 30], &[], Some(30)),
        (&[10, 20, 30], &[5], Some(4)),
        (&[10, 20, 30], &[25], Some(24)),
        (&[10, 20, 30], &[31], Some(30)),
        (&[10, 20, 30], &[15, 25, 40], Some(14)),
        (&[10, 20, 30], &[35, 40], Some(30)),
    ];
    for (acknowledged, open, want) in cases {
        let pg = db.postgres();
        pg.batch_execute("TRUNCATE batch, open_epoch")
            .await
            .unwrap();
        for (i, epoch) in acknowledged.iter().enumerate() {
            let writer = ["live", "bulk", "import:1"][i % 3];
            pg.execute(
                "INSERT INTO batch VALUES ($1, $2, 'epoch', 0, 0, 0)",
                &[epoch, &writer],
            )
            .await
            .unwrap();
        }
        for (i, epoch) in open.iter().enumerate() {
            let writer = ["bulk", "live", "import:2"][i % 3];
            pg.execute("INSERT INTO open_epoch VALUES ($1, $2)", &[epoch, &writer])
                .await
                .unwrap();
        }
        assert_eq!(
            open_epoch::end_of_walk(pg).await.unwrap(),
            want,
            "{acknowledged:?} acknowledged, {open:?} open"
        );
    }

    // Both lanes open: the walk ends below the lower one, and W is that of the live lane, however far the watermark of
    // history is, also after a first epoch of a restart, which has W 0.
    let pg = db.postgres();
    pg.batch_execute(
        "TRUNCATE batch, open_epoch;
         INSERT INTO batch VALUES (10, 'live', to_timestamp(100), 0, 0, 0), (20, 'bulk', to_timestamp(900), 0, 0, 0),
             (30, 'live', 'epoch', 0, 0, 0);
         INSERT INTO open_epoch VALUES (25, 'bulk'), (35, 'live')",
    )
    .await
    .unwrap();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert_eq!(c.end_of_walk().await.unwrap(), Some(24));
    assert_eq!(c.w_ms().await.unwrap(), Some(100_000));
}

// Property: a take of the running chain whose answer was lost leaves an open row that holds the walk only up to the
// next acknowledged epoch of its lane: that epoch leaves no row of the lane, the walk ends at it, and the row of an
// import stays.
// Source of truth: the row planted here in the state that such a take leaves (its transaction committed, no epoch sent
// under it), the seal time of the test's clock, and `open_epoch` by SQL.
#[tokio::test]
async fn lost_take_leaves_no_open_row() {
    let db = TempDb::without_fsync().await;
    let start = SEAL_MS;
    let mut run = Run::start_hot(&db, start, 0, Hot::Every).await;
    let first = run.epoch().await.epoch;
    let lost = i64::try_from(first).unwrap() + 1;
    for (epoch, writer) in [(lost, "live"), (1, "import:4")] {
        db.postgres()
            .execute("INSERT INTO open_epoch VALUES ($1, $2)", &[&epoch, &writer])
            .await
            .unwrap();
    }
    let end = async || open_epoch::end_of_walk(db.postgres()).await.unwrap();
    assert_eq!(end().await, Some(0));
    let second = run.epoch().await.epoch;
    assert_eq!(open_rows(&db).await, [(1, "import:4".to_owned())]);
    assert_eq!(
        open_epoch::release(db.postgres(), of_run(4)).await.unwrap(),
        1
    );
    assert_eq!(end().await, Some(second));
    run.stop().await;
}

// Property: a writer has one name in `open_epoch`, `batch` and `job`, and only that text names it. Source of truth: the
// comments of `batch.writer` and `open_epoch.writer` in docs/spec/data.md#postgresql, by hand.
#[test]
fn writer_names() {
    for (writer, name) in [
        (LIVE, "live"),
        (BULK, "bulk"),
        (of_run(1), "import:1"),
        (of_run(u16::MAX), "import:65535"),
    ] {
        assert_eq!(writer.to_string(), name);
        assert_eq!(BodyWriter::parse(name), Some(writer));
    }
    for name in [
        "",
        "Live",
        "collect",
        "census",
        "import",
        "import:",
        "import:0",
        "import:65536",
        "import:-1",
        "import:+1",
        "import:01",
        "import:1 ",
    ] {
        assert_eq!(BodyWriter::parse(name), None, "{name:?}");
    }
}
