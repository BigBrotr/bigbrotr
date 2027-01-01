//! The text index of `events` and its switch (docs/spec/config.md#search), as maintain works it: `off` or `on` at each
//! tick, and the build of each partition.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{IndexStep, SearchSurface};
use bigbrotr_core::{Kind, KindRuns};
use bigbrotr_store::migrations::{Mode, migrate};
use bigbrotr_store::ops::text_index::{MemoryErrors, TextIndex, from, place};
use bigbrotr_store::testkit::TempDb;

async fn run(db: &TempDb, sql: &str) {
    let ran = db.clickhouse().query_raw(sql).execute().await;
    ran.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The bytes of the index `name` in the active parts of `events`.
async fn bytes(db: &TempDb, name: &str) -> u64 {
    db.clickhouse()
        .query(
            "SELECT sum(data_compressed_bytes) FROM system.data_skipping_indices \
             WHERE database = currentDatabase() AND table = 'events' AND name = ?",
        )
        .bind(name)
        .fetch_one()
        .await
        .unwrap()
}

/// The insert of collect: 2,000 events of the salt `salt` in each of three months, one part a month.
async fn collect_inserts(db: &TempDb, salt: &str) {
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SELECT 1, SHA256('a'), 1796000000 + (number % 3) * 2678400, SHA256(concat('{salt}', toString(number))), \
         toFixedString('', 64), [], concat('gm ', toString(number)) AS t, length(t), 'full', 20785 FROM numbers(6000)"
    );
    let ran = db.clickhouse_as("collect").query_raw(&sql).execute().await;
    ran.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The granules that a word of no event leaves to read: 0 when every part has the index, which knows each word.
async fn unindexed(db: &TempDb) -> u64 {
    let plan: Vec<String> = db
        .clickhouse()
        .query(
            "EXPLAIN indexes = 1 SELECT id FROM events WHERE hasAllTokens(search_text, ['nobody'])",
        )
        .fetch_all()
        .await
        .unwrap();
    let index = plan.iter().position(|l| l.trim() == "Name: search_text");
    let granules = plan[index.unwrap_or_else(|| panic!("{plan:?}"))..]
        .iter()
        .find_map(|l| l.trim().strip_prefix("Granules: "));
    let (left, _) = granules
        .and_then(|g| g.split_once('/'))
        .unwrap_or_else(|| panic!("{plan:?}"));
    left.parse().unwrap()
}

/// Switches the index off, and waits until its data is gone.
async fn turn_off(db: &TempDb, index: &TextIndex<'_>) {
    let gone = async {
        while !index.off().await.unwrap().is_off() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let gone = tokio::time::timeout(Duration::from_secs(300), gone).await;
    gone.unwrap_or_else(|_| panic!("the data of the index is still there"));
    assert_eq!(bytes(db, "search_text").await, 0);
}

/// One start of maintain with the key on, to its end.
async fn turn_on(index: &TextIndex<'_>) {
    let reading = index.on(&KindRuns::all()).await.unwrap();
    if reading.state() == SearchSurface::Building {
        for (id, _) in index.left(None).await.unwrap().0 {
            index.build(&id).await.unwrap();
        }
        index.built().await.unwrap();
    }
    let state = index.read().await.unwrap().state();
    assert_eq!(state, SearchSurface::Ready);
}

// Property: the state is `disabled` after the migration, `building` from the first step of the build to its last and
// while a build of the index waits in the engine, and else `ready`; an empty archive is `ready` at once. Source of
// truth: docs/spec/config.md#search, and the settings and the mutation that the test makes.
#[tokio::test]
async fn search_index_states() {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    let state = async || index.read().await.unwrap().state();
    assert_eq!(state().await, SearchSurface::Disabled);
    assert_eq!(
        index.on(&KindRuns::all()).await.unwrap().state(),
        SearchSurface::Ready
    );
    assert_eq!(state().await, SearchSurface::Ready);

    turn_off(&db, &index).await;
    collect_inserts(&db, "a").await;
    assert_eq!(state().await, SearchSurface::Disabled);
    assert_eq!(
        index.on(&KindRuns::all()).await.unwrap().state(),
        SearchSurface::Building
    );
    let (partitions, rows) = index.left(None).await.unwrap();
    assert_eq!((partitions.len(), rows), (3, 6_000));
    let newest_first = partitions.windows(2).all(|two| two[0].0 > two[1].0);
    assert!(newest_first, "{partitions:?}");
    let left = index.left(Some(place(&partitions[0].0))).await.unwrap();
    assert_eq!(left, (partitions[1..].to_vec(), 6_000));
    for (id, _) in &partitions {
        assert_eq!(state().await, SearchSurface::Building);
        index.build(id).await.unwrap();
    }
    index.built().await.unwrap();
    assert_eq!(state().await, SearchSurface::Ready);

    run(&db, "SYSTEM STOP MERGES events").await;
    run(&db, "ALTER TABLE events MATERIALIZE INDEX search_text").await;
    assert_eq!(state().await, SearchSurface::Building);
    index.end().await.unwrap();
    assert_eq!(state().await, SearchSurface::Ready);
}

// Property: the build begins with the kinds of every time, and then goes from the newest partition to the oldest one, that
// of 2040 and later first and that of before 2020 last; from where it came it goes on with the older ones. So with a
// month built the index has every event from its first second on, of whatever kind, and before that it says no second.
// Source of truth: the partitions, by hand.
#[tokio::test]
async fn a_build_goes_back_in_time() {
    let db = TempDb::new().await;
    let sql = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SELECT at = 1700000000 ? 0 : 1, SHA256('a'), at, SHA256(toString(at)), toFixedString('', 64), [], 'gm', 2, 'full', 20785 \
         FROM (SELECT arrayJoin([1500000000, 1577836800, 1700000000, 1812000000, 2208988799, 2208988800]) AS at)";
    run(&db, sql).await;
    let index = TextIndex::of(db.store()).await.unwrap();
    let of = [
        ("2", None),
        ("1", Some(2_208_988_800)),
        ("203912", Some(2_206_310_400)),
        ("202706", Some(1_811_808_000)),
        ("202001", Some(1_577_836_800)),
        ("0", Some(0)),
    ];
    let mut built = None;
    for n in 0..=of.len() {
        let (left, rows) = index.left(built).await.unwrap();
        let left: Vec<&str> = left.iter().map(|(id, _)| id.as_str()).collect();
        let older: Vec<&str> = of[n..].iter().map(|(id, _)| *id).collect();
        assert_eq!((left, rows), (older, 6));
        built = of.get(n).map(|(id, _)| place(id));
        assert_eq!(from(built), of.get(n).and_then(|(_, first)| *first));
    }
}

// Property: the index goes by the setting of the `collect` of its database, also beside a user of the operator whose name
// ends in `_collect` and who may read the record: that one excludes the index from its inserts. Source of truth: the
// setting of that `collect`, as the engine lists it.
#[tokio::test]
async fn a_user_of_the_operator_is_not_collect() {
    const SETTING: &str = "exclude_materialize_skip_indexes_on_insert";
    let db = TempDb::unmigrated().await;
    migrate(db.store(), Mode::Apply).await.unwrap();
    let user = db.own("data_collect");
    let made = format!("CREATE USER {user} HOST NONE SETTINGS {SETTING} = 'search_text'");
    run(&db, &made).await;
    run(&db, &format!("GRANT SELECT ON {}.* TO {user}", db.name())).await;
    let excludes: bool = db
        .clickhouse()
        .query(
            "SELECT count() > 0 FROM system.settings_profile_elements \
             WHERE user_name = ? AND setting_name = ? AND value = 'search_text'",
        )
        .bind(db.user("collect"))
        .bind(SETTING)
        .fetch_one()
        .await
        .unwrap();
    let index = TextIndex::of(db.store()).await.unwrap();
    assert_eq!(index.read().await.unwrap().is_off(), excludes);
}

// Property: with the key off, inserts of collect and a merge leave no byte of the index, also what an insert built
// before the first tick of maintain, and `insert_day_mm` is built all the same; the on key builds the index of every part, one
// partition at a time, from each point at which a maintain can stop; then the inserts of collect have it too; the off
// key takes the data away. Source of truth: docs/spec/config.md#search, the sizes and the plan of the engine, and
// `system.mutations`.
#[tokio::test]
async fn search_switch() {
    let db = TempDb::without_fsync().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    let ddl: String = db
        .clickhouse()
        .query("SHOW CREATE TABLE events")
        .fetch_one()
        .await
        .unwrap();
    assert!(
        ddl.contains("text_index_max_memory_usage_before_flush = 268435456"),
        "{ddl}"
    );
    // Maintain has not seen the user yet.
    collect_inserts(&db, "first").await;
    assert!(bytes(&db, "search_text").await > 0);
    turn_off(&db, &index).await;

    // Stopped after the mark, after the setting of the table, and after the first partition.
    for steps in 0..3 {
        collect_inserts(&db, &format!("off {steps}")).await;
        run(&db, "OPTIMIZE TABLE events FINAL").await;
        assert_eq!(bytes(&db, "search_text").await, 0);
        assert!(bytes(&db, "insert_day_mm").await > 0);
        assert!(unindexed(&db).await > 0);

        if steps > 0 {
            run(
                &db,
                "ALTER TABLE events RESET SETTING exclude_materialize_skip_indexes_on_merge",
            )
            .await;
        }
        if steps > 1 {
            let first = &index.left(None).await.unwrap().0[0].0;
            index.build(first).await.unwrap();
        }
        turn_on(&index).await;
        assert_eq!(unindexed(&db).await, 0, "stopped after step {steps}");
        collect_inserts(&db, &format!("on {steps}")).await;
        assert_eq!(unindexed(&db).await, 0, "an insert of collect");
        turn_off(&db, &index).await;
    }
    let at_once: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM system.mutations AS a, system.mutations AS b \
             WHERE a.database = currentDatabase() AND b.database = currentDatabase() \
             AND position(a.command, 'MATERIALIZE INDEX search_text') > 0 \
             AND position(b.command, 'MATERIALIZE INDEX search_text') > 0 \
             AND (length(a.mutation_id), a.mutation_id) < (length(b.mutation_id), b.mutation_id) \
             AND b.create_time < a.finish_time",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(at_once, 0, "two builds at once");
}

// search::kinds_change_rebuilds. Property: a change of the kinds goes through `building` to `ready`, and then the index
// gives the events of the new kinds that hold a word, those of a full scan: none of the kinds before stays in it, from
// each of a wider, a narrower and another set, and an insert after the change has them too. Source of truth: a scan of
// the contents of these kinds.
#[tokio::test]
async fn search_kinds_change_rebuilds() {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    let insert = async |salt: &str| {
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT [1, 7, 6300][1 + number % 3], SHA256('a'), 1796000000 + (number % 2) * 2678400, \
             SHA256(concat('{salt}', toString(number))), toFixedString('', 64), [], \
             if(number % 5 = 0, 'gm all', 'hello') AS t, length(t), 'full', 20785 FROM numbers(3000)"
        );
        let ran = db.clickhouse_as("collect").query_raw(&sql).execute().await;
        ran.unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    let ids = async |cond: &str| -> Vec<String> {
        let sql = format!("SELECT hex(id) FROM events WHERE {cond} ORDER BY id");
        db.clickhouse().query(&sql).fetch_all().await.unwrap()
    };
    insert("before").await;
    let one = |k: u16| [Kind(k)].into_iter().collect::<KindRuns>();
    for (kinds, list) in [
        (one(1), "1"),
        (KindRuns::all(), "1, 7, 6300"),
        (one(7), "7"),
        (one(6300), "6300"),
    ] {
        let reading = index.on(&kinds).await.unwrap();
        assert_eq!(reading.state(), SearchSurface::Building, "{list}");
        for (id, _) in index.left(None).await.unwrap().0 {
            index.build(&id).await.unwrap();
        }
        index.built().await.unwrap();
        let state = index.on(&kinds).await.unwrap().state();
        assert_eq!(state, SearchSurface::Ready, "{list}");
        insert(list).await;
        assert_eq!(unindexed(&db).await, 0, "{list}");
        let scan = ids(&format!("content LIKE 'gm%' AND kind IN ({list})")).await;
        assert!(!scan.is_empty());
        assert_eq!(
            ids("hasAllTokens(search_text, ['gm'])").await,
            scan,
            "{list}"
        );
    }
    turn_off(&db, &index).await;
    assert_eq!(ids("search_text != ''").await, Vec::<String>::new());
}

// Property: the off key does not wait for the end of the clear, which the engine starts only after the merges that run;
// an on key that comes before that end builds the index of every part all the same. Source of truth:
// docs/spec/config.md#search, docs/spec/code.md#maintain-jobs (a tick waits for no job), and the plan of the engine.
#[tokio::test]
async fn search_on_during_a_clear() {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    collect_inserts(&db, "a").await;
    turn_on(&index).await;
    assert_eq!(unindexed(&db).await, 0);

    run(&db, "SYSTEM STOP MERGES events").await;
    // With no merge the clear never ends: the time is only for an `off` that waits for it.
    let off = tokio::time::timeout(Duration::from_secs(60), index.off()).await;
    let off_waits = off.is_err();
    assert_eq!(
        index.on(&KindRuns::all()).await.unwrap().state(),
        SearchSurface::Building
    );
    let partitions = index.left(None).await.unwrap().0;
    let behind_the_clear = async {
        // The build reads the state once before its statement.
        for _ in 0..10 {
            index.read().await.unwrap();
        }
        let queued: u64 = db
            .clickhouse()
            .query(
                "SELECT count() FROM system.mutations WHERE database = currentDatabase() AND NOT is_done \
                 AND position(command, 'MATERIALIZE INDEX') > 0",
            )
            .fetch_one()
            .await
            .unwrap();
        run(&db, "SYSTEM START MERGES events").await;
        queued
    };
    let (first, queued) = tokio::join!(index.build(&partitions[0].0), behind_the_clear);
    first.unwrap();
    for (id, _) in &partitions[1..] {
        index.build(id).await.unwrap();
    }
    index.built().await.unwrap();
    assert_eq!((unindexed(&db).await, queued, off_waits), (0, 0, false));
}

// Property: an insert into `events` that fails on memory is found, also one that failed before its first block; an
// insert into another table that reads `events`, as each statistics job does, is none, for a job over its memory cuts
// its slice and goes on, and neither is a query that a person sends. Source of truth: docs/spec/config.md#search-guard, docs/spec/statistics.md#slice-cut, and the
// two statements that the engine refuses here. With no memory error of the engine after a look, the next one reads no log:
// it does not see the row that is there.
#[tokio::test]
async fn search_failed_inserts() {
    // The text of the insert as the client writes it for the writer of collect, then that of a statement.
    for (insert, bytes) in [
        ("INSERT INTO `events`(`kind`,`content`) SELECT 1, 'gm'", "1"),
        (
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, SHA256('a'), 1796000000, SHA256(toString(number)), toFixedString('', 64), [], \
             repeat(toString(cityHash64(number)), 50), 900, 'full', 20785 FROM numbers(200000)",
            "30000000",
        ),
    ] {
        let db = TempDb::new().await;
        let index = TextIndex::of(db.store()).await.unwrap();
        let since = SystemTime::now() - Duration::from_secs(60);
        collect_inserts(&db, "a").await;
        run(&db, "CREATE TABLE of_a_job (h UInt64) ENGINE = Memory").await;
        let refused = async |ch: clickhouse::Client, sql: &str, bytes: &str| {
            let ran = ch.query_raw(sql).with_setting("max_memory_usage", bytes);
            let refused = ran.execute().await.unwrap_err().to_string();
            assert!(refused.contains("Code: 241"), "{refused}");
        };
        refused(
            db.clickhouse().clone(),
            "INSERT INTO of_a_job SELECT cityHash64(e.id, n.number) FROM events AS e, numbers(1000) AS n GROUP BY 1",
            "30000000",
        )
        .await;
        let of_a_person = "SELECT id, count() FROM events GROUP BY id";
        refused(db.clickhouse().clone(), of_a_person, "1").await;
        let mut looked = None;
        assert_eq!(index.failed(since, &mut looked).await.unwrap(), None);
        assert!(looked.is_some());
        refused(db.clickhouse_as("collect"), insert, bytes).await;
        let stop = index.failed(since, &mut looked).await.unwrap().unwrap();
        assert_eq!(stop.step, IndexStep::Insert, "{insert}");

        // Until no other test of the engine fails on memory between the two reads.
        loop {
            let errors = index.memory_errors().await.unwrap();
            assert!(errors.count > 0);
            let long_after = Some(MemoryErrors {
                read_s: errors.last_s + 3_600,
                ..errors
            });
            let mut looked = long_after;
            let stop = index.failed(since, &mut looked).await.unwrap();
            if looked == long_after {
                assert_eq!(stop, None, "{insert}");
                break;
            }
        }
    }
}

// Property: a write that failed before `since` stops nothing, also one in the same second, as when the operator changes the
// key right after a failure; one after it does. Source of truth: the rows that this test writes into the log of the engine,
// each at its microsecond.
#[tokio::test]
async fn a_failure_before_the_start_is_none() {
    let db = TempDb::new().await;
    let index = TextIndex::of(db.store()).await.unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let second = now.as_secs() - 60;
    let since = UNIX_EPOCH + Duration::from_millis(second * 1_000 + 500);
    let fails_at = async |ms: u64| {
        let at = second * 1_000_000 + ms * 1_000;
        run(
            &db,
            &format!(
                "INSERT INTO system.part_log (event_type, event_date, event_time, event_time_microseconds, database, \
                 table, error) WITH fromUnixTimestamp64Micro({at}) AS at \
                 SELECT 'MergeParts', toDate(at), toDateTime(at), at, currentDatabase(), 'events', 241"
            ),
        )
        .await;
    };
    fails_at(499).await;
    assert_eq!(index.failed(since, &mut None).await.unwrap(), None);
    fails_at(501).await;
    let stop = index.failed(since, &mut None).await.unwrap().unwrap();
    let at_ms = i64::try_from(second * 1_000 + 501).unwrap();
    assert_eq!((stop.step, stop.at_ms), (IndexStep::Merge, at_ms));
}
