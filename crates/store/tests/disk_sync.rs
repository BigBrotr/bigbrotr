//! Which form puts the rows of an epoch on the disk: the proof of a folder, what `migrate` sets, what `doctor` says, and
//! what a role does with inserts that nothing syncs (docs/spec/flow.md#one-sync).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use bigbrotr_store::disk_sync::{SYNCED, set_form};
use bigbrotr_store::testkit::{OwnClickHouse, TempDb};
use bigbrotr_store::{Error, Store};

/// The tables of `SYNCED` that ClickHouse syncs at each insert.
async fn synced(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() AND has(?, name) \
             AND match(engine_full, 'fsync_after_insert = 1') AND match(engine_full, 'fsync_part_directory = 1') \
             ORDER BY name",
        )
        .bind(SYNCED.as_slice())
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
    // Docker gives another port. A role with no folder names every table that nothing syncs.
    let addr = own.url().trim_start_matches("http://").parse().unwrap();
    let admin = db.store_through("bigbrotr", addr).await;
    let admin = admin.on_disk(folder).await.unwrap();
    set_form(&admin).await.unwrap();
    let role = db.store_through("collect", addr).await;
    assert_eq!(unsynced(role, None).await, all(), "right after a start");
}

// Property: with `derived` on a disk of its own, `migrate` turns the sync of each insert off only when it sees a folder of
// a proven file system on each of the two disks; `tmpfs` is none. Source of truth: docs/spec/flow.md#one-sync,
// the settings in `system.tables`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_of_two_disks_is_proven() {
    for (mount, is_proven) in [(["-v", "/derived"], true), (["--tmpfs", "/derived"], false)] {
        let own = OwnClickHouse::start_with(Path::new(env!("CARGO_TARGET_TMPDIR")), &mount);
        let db = TempDb::on_clickhouse(&own.url()).await;
        let addr = own.url().trim_start_matches("http://").parse().unwrap();
        let admin = db.store_through("bigbrotr", addr).await;
        let admin = admin.on_disk(Some(Path::new("/"))).await.unwrap();
        set_form(&admin).await.unwrap();
        let want = if is_proven { Vec::new() } else { all() };
        assert_eq!(synced(&db).await, want, "{mount:?}");
        let disk = "SELECT disks[1] FROM system.storage_policies WHERE policy_name = 'derived'";
        let disk: String = db.clickhouse().query(disk).fetch_one().await.unwrap();
        assert_eq!(disk, "second");
    }
}

// Property: what tells a start which parts can be missing on the disk, held against ClickHouse itself. A part that a merge
// made of two is not in doubt, and ClickHouse synced each file of it, also of parts that nothing had synced; an insert
// has no sync and is in doubt, in a table that merges equal keys and in a plain one, and so is each part that a mutation,
// a REPLACE, an ATTACH or a RESTORE made, whatever its level. Source of truth: the fsync calls of each statement in
// `system.query_log`, and the files of the part in `system.parts`.
#[tokio::test]
async fn a_merged_part_is_synced_and_an_insert_is_in_doubt() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let run = async |sql: String| ch.query(&sql).execute().await.unwrap();
    let syncs = async |like: String| -> u64 {
        let sql = "SELECT ProfileEvents['FileSync'] FROM system.query_log WHERE current_database = ? \
                   AND type = 'QueryFinish' AND query LIKE ";
        db.query_log::<u64>(&format!("{sql}'{like}'"), 1).await[0]
    };
    let relay =
        "id, url, network, host, norm_version, secret_path, discovered_at, discovered_source";
    for (table, columns, row) in [
        (
            "relay_urls",
            relay,
            "number, 'wss://a.example', 'clearnet', 1, 1, 0, now64(3), 'seed'",
        ),
        (
            "relay_state_log",
            "relay_url_id, at, from_state, to_state, health, round_outcome, alias_of, reason, round",
            "number, now64(3), '', 'active', 'up', '', 0, 'x', 0",
        ),
    ] {
        for of in [table.to_owned(), format!("{table}_beside")] {
            if of != table {
                run(format!("CREATE TABLE {of} AS {table}")).await;
            }
            let off = "fsync_after_insert = 0, fsync_part_directory = 0";
            run(format!("ALTER TABLE {of} MODIFY SETTING {off}")).await;
            run(format!("SYSTEM STOP MERGES {}.{of}", db.name())).await;
        }
        let beside = format!("{table}_beside");
        for n in 1..=2_u32 {
            let insert =
                format!("INSERT INTO {table} ({columns}) SELECT {row} FROM numbers({n}, 10)");
            run(insert).await;
        }
        assert_eq!(db.in_doubt(table).await.len(), 2, "{table}: two inserts");
        assert_eq!(
            syncs(format!("INSERT INTO {table} (%numbers(1, 10)")).await,
            0
        );

        run(format!(
            "ALTER TABLE {beside} ATTACH PARTITION ID 'all' FROM {table}"
        ))
        .await;
        assert_eq!(db.in_doubt(&beside).await.len(), 2, "{table}: attached");

        run(format!("SYSTEM START MERGES {}.{table}", db.name())).await;
        run(format!("OPTIMIZE TABLE {table} FINAL")).await;
        assert_eq!(db.in_doubt(table).await, [""; 0], "{table}: a merge");
        let files: u64 = ch
            .query(
                "SELECT count() FROM system.parts_columns WHERE database = currentDatabase() AND table = ? AND active",
            )
            .bind(table)
            .fetch_one()
            .await
            .unwrap();
        // A compact part has one file for its columns, and the files of the part beside them.
        let calls = syncs(format!("OPTIMIZE TABLE {table} FINAL")).await;
        assert!(
            files > 0 && calls >= 8,
            "{table}: {calls} syncs of a merged part"
        );

        let of = if table == "relay_urls" {
            "discovered_source"
        } else {
            "reason"
        };
        run(format!(
            "ALTER TABLE {table} UPDATE {of} = 'y' WHERE 1 SETTINGS mutations_sync = 1"
        ))
        .await;
        assert_eq!(
            db.in_doubt(table).await,
            [""; 0],
            "{table}: a mutation of a merged part"
        );
        run(format!(
            "INSERT INTO {table} ({columns}) SELECT {row} FROM numbers(3, 10)"
        ))
        .await;
        run(format!(
            "ALTER TABLE {table} UPDATE {of} = 'z' WHERE 1 SETTINGS mutations_sync = 1"
        ))
        .await;
        assert_eq!(
            db.in_doubt(table).await.len(),
            1,
            "{table}: a mutation of an insert"
        );

        run(format!(
            "ALTER TABLE {beside} REPLACE PARTITION ID 'all' FROM {table}"
        ))
        .await;
        assert_eq!(
            db.in_doubt(&beside).await.len(),
            2,
            "{table}: replaced, one of them merged"
        );

        let backup = format!("Memory('{}_{table}')", db.name());
        // A backup in memory lives as long as its session.
        for step in [
            format!("BACKUP TABLE {beside} TO {backup} FORMAT Null"),
            format!("RESTORE TABLE {beside} AS {table}_back FROM {backup} FORMAT Null"),
        ] {
            let step = ch.query(&step).with_setting("session_id", db.name());
            step.execute().await.unwrap();
        }
        assert_eq!(
            db.in_doubt(&format!("{table}_back")).await.len(),
            2,
            "{table}: restored"
        );
    }
    // The schema gives each table that ClickHouse merges the setting that the sync of a merge hangs on.
    let without: Vec<String> = ch
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() AND engine LIKE '%MergeTree' \
             AND NOT match(engine_full, 'min_rows_to_fsync_after_merge = 1(,|$)')",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(without, [""; 0]);
}
