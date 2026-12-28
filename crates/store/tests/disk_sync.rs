//! Which form puts the rows of an epoch on the disk: the proof of a folder, what `migrate` sets, what `doctor` says, and
//! what a role does with inserts that nothing syncs (docs/spec/flow.md#one-sync).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use bigbrotr_core::url::canonical;
use bigbrotr_store::disk_sync::{SYNCED, set_form};
use bigbrotr_store::testkit::{self, OwnClickHouse, TempDb};
use bigbrotr_store::writer::{Change, CursorMove, whole_journal};
use bigbrotr_store::{Error, Store};

/// The tables of `SYNCED` that ClickHouse syncs at each insert.
async fn synced(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() AND has(?, name) \
             AND match(engine_full, 'fsync_after_insert = 1') AND match(engine_full, 'fsync_part_directory = 1') \
             ORDER BY name",
        )
        .bind(SYNCED)
        .fetch_all()
        .await
        .unwrap()
}

fn all() -> Vec<String> {
    let mut names = SYNCED.map(str::to_owned).to_vec();
    names.sort();
    names
}

/// The tables with no sync that keep `role` from its start; none when it starts.
async fn unsynced(role: Store, folder: Option<&Path>) -> Vec<String> {
    match role.with_disk(folder).await {
        Ok(_) => Vec::new(),
        Err(Error::NotSynced { tables }) => tables,
        Err(e) => panic!("{e}"),
    }
}

// Property: a role that has no folder of the disk of ClickHouse starts while ClickHouse syncs each insert, and does not
// start on a table with no sync: the error names each such table. `/proc` is a folder of no proven file system. Source
// of truth: docs/spec/flow.md#one-sync, the settings in `system.tables`.
#[tokio::test]
async fn a_role_with_no_folder_needs_synced_inserts() {
    let db = TempDb::new().await;
    assert_eq!(synced(&db).await, all());
    let folders = [None, Some(Path::new("/proc"))];
    for folder in folders {
        let role = db.store_as("collect").await;
        assert_eq!(unsynced(role, folder).await, [""; 0]);
    }
    for table in ["events", "by_arrival"] {
        let off = format!("ALTER TABLE {table} MODIFY SETTING fsync_after_insert = 0");
        db.clickhouse().query(&off).execute().await.unwrap();
    }
    for folder in folders {
        let role = db.store_as("collect").await;
        assert_eq!(unsynced(role, folder).await, ["by_arrival", "events"]);
    }
    set_form(db.store()).await.unwrap();
    assert_eq!(synced(&db).await, all());
}

// Property: `migrate` refuses while the journal of live holds an epoch that this build cannot read, by its number and the
// way back, and not one that it can read, nor an empty database. Source of truth: an epoch that the writer of this build
// left there, and a row of other bytes.
#[tokio::test]
async fn an_epoch_of_another_version_stops_migrate() {
    whole_journal(TempDb::unmigrated().await.store())
        .await
        .unwrap();
    let mut db = TempDb::new().await;
    let relay = canonical("wss://relay.example").unwrap();
    let relay = db.store().relay_id(&relay, "operator").await.unwrap();
    db.sync_with(|| Err("no disk".to_owned()));
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(1);
    epoch.push_cursor(CursorMove {
        relay,
        pos: Change::Set(5),
        pinned: Change::Keep,
    });
    testkit::commit(&mut writer, &mut epoch).await.unwrap();
    let held = "SELECT count(*) FROM live_journal";
    let held: i64 = db.postgres().query_one(held, &[]).await.unwrap().get(0);
    assert_eq!(held, 1);
    whole_journal(db.store()).await.unwrap();
    let other = "INSERT INTO live_journal (epoch, part, parts, ins, acked, whole) VALUES (7, 0, 1, 20796, true, 'x')";
    db.postgres().batch_execute(other).await.unwrap();
    match whole_journal(db.store()).await.unwrap_err() {
        Error::MigrateRefused { reason, fix } => {
            assert!(reason.contains("epoch 7 "), "{reason}");
            assert!(fix.contains("compose.yaml.<version>"), "{fix}");
        }
        e => panic!("{e}"),
    }
}

// Property: on a local disk whose folder the roles see, `migrate` turns the sync of each insert off and collect and the
// census start, each time that they ask, also beside writes on that disk and right after a start of ClickHouse; a
// `migrate` that sees no folder turns it on again. Source of truth: the settings in `system.tables`, and
// docs/spec/flow.md#one-sync. The server is the test's own, as the shared one keeps its data in memory; Docker keeps the
// volume on ext4 or XFS, in `/` or in a folder right in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_of_the_disk_gives_the_one_call() {
    let own = OwnClickHouse::start(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let db = TempDb::on_clickhouse(&own.url()).await;
    let addr = own.url().trim_start_matches("http://").parse().unwrap();
    let folder = Some(Path::new("/"));
    let admin = async || {
        let admin = db.store_through("bigbrotr", addr).await;
        admin.on_disk(folder).await.unwrap()
    };
    set_form(&admin().await).await.unwrap();
    assert_eq!(synced(&db).await, [""; 0]);
    let load = "CREATE TABLE load ENGINE = MergeTree ORDER BY () AS \
                SELECT randomString(1000) FROM numbers(200000)";
    db.clickhouse().query(load).execute().await.unwrap();
    for _ in 0..5 {
        let again = "INSERT INTO load SELECT randomString(1000) FROM numbers(200000)";
        let write = db.clickhouse().query(again).execute();
        let starts = async {
            for user in ["collect", "census"] {
                let role = db.store_through(user, addr).await;
                assert_eq!(unsynced(role, folder).await, [""; 0], "{user}");
            }
        };
        let (written, ()) = tokio::join!(write, starts);
        written.unwrap();
    }
    set_form(db.store()).await.unwrap();
    assert_eq!(synced(&db).await, all());
    own.docker(&["restart", own.name()]);
    own.ready();
    set_form(&admin().await).await.unwrap();
    assert_eq!(synced(&db).await, [""; 0], "right after a start");
}
