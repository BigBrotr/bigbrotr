//! Saving and bringing back on real engines, with a folder as the target: what stands there after a night, also after one
//! that was stopped at many places, and what comes back of it.
//!
//! A test over 10 s is one of whole nights and restores that are stopped at 15 to 30 places each: 1,000 to 3,000 statements,
//! with nothing that waits. A decision of the plan has its table in `save/plan/tests.rs`, with no engine.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;

use bigbrotr_core::time::{Date, unix_ms};
use bigbrotr_core::{Access, Event, Method, PubKey, RelayId, clock};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::door::{self, What};
use bigbrotr_store::pg::rows::installation;
use bigbrotr_store::save::{self, Due, Mended, Month, Restore, Target};
use bigbrotr_store::tables::{Saved, TABLES};
use bigbrotr_store::testkit::{self, Manual, TempDb, object_store};
use bigbrotr_store::upkeep::{Turn, Waits};
use bigbrotr_store::writer::{Block, Checkpoint, PresenceChange};
use bigbrotr_store::{Engine, Error, Store};
use chain_common::known_copy;
use serde_json::Value;

/// A folder of the test that goes with it.
struct Folder(PathBuf);

impl Folder {
    fn new(db: &TempDb, name: &str) -> Folder {
        Folder(std::env::temp_dir().join(format!("bigbrotr-save-{}-{name}", db.name())))
    }

    fn target(&self) -> Target {
        Target::folder(self.0.clone())
    }

    /// The paths of its files, sorted.
    fn files(&self) -> Vec<String> {
        fn walk(root: &Path, at: &Path, files: &mut Vec<String>) {
            for entry in std::fs::read_dir(at).into_iter().flatten() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => walk(root, &path, files),
                    false => files.push(path.strip_prefix(root).unwrap().display().to_string()),
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.0, &self.0, &mut files);
        files.sort_unstable();
        files
    }

    /// Every file with its bytes.
    fn contents(&self) -> BTreeMap<String, Vec<u8>> {
        let read = |path: String| (path.clone(), std::fs::read(self.0.join(path)).unwrap());
        self.files().into_iter().map(read).collect()
    }

    /// The rows by table of each copy that counts, by what it is of: `days/2026-12-30`.
    fn copies(&self) -> BTreeMap<String, Vec<BTreeMap<String, u64>>> {
        let mut copies: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for path in self.files().iter().filter(|p| p.ends_with("/list.json")) {
            let list: Value =
                serde_json::from_slice(&std::fs::read(self.0.join(path)).unwrap()).unwrap();
            let rows = |engine: &str| {
                let tables = list[engine].as_array().cloned().unwrap_or_default();
                let rows = tables.into_iter().map(|t| {
                    (
                        t["table"].as_str().unwrap().to_owned(),
                        t["rows"].as_u64().unwrap(),
                    )
                });
                rows.collect::<BTreeMap<_, _>>()
            };
            let names: Vec<&str> = path.split('/').collect();
            let what = names[1..names.len() - 2].join("/");
            copies.entry(what).or_default().push(rows("clickhouse"));
        }
        copies
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn run(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{e}: {sql}"));
}

async fn number(db: &TempDb, sql: &str) -> u64 {
    let n = db.clickhouse().query(sql).fetch_one::<u64>().await;
    n.unwrap_or_else(|e| panic!("{e}: {sql}"))
}

fn today() -> Date {
    Date::from_days(unix_ms(clock::now()).div_euclid(86_400_000))
}

/// The events of a day, two thirds of them of months gone by and one third profiles; each on two relays of three; the
/// reading that gave them; a check; and the count of the day before. Each id ends with a zero byte, and so does each short
/// form of a pubkey: the engine compares two texts of different types as different there.
async fn work(db: &TempDb, day: Date) {
    let d = day.days();
    let events = format!(
        "WITH SHA256(toString(number % 7)) AS of, SHA256(toString(({d}, number))) AS any \
         SELECT [1, 7, 0][number % 3 + 1] AS kind, \
           toFixedString(substring(of, 1, 3) || '\\0abc\\0' || substring(of, 9), 32) AS pubkey, \
           1792000000 + number * 200000 AS created_at, toFixedString(substring(any, 1, 31) || '\\0', 32) AS id, \
           SHA256('a') || SHA256('b') AS sig, [['t', toString(number)]] AS tags, 'text ' || toString(number) AS content, \
           length(content) AS content_len, {d} AS insert_day FROM numbers(30)"
    );
    let copies = format!(
        "SELECT created_at, id, 1 + (number + r) % 3 AS relay_url_id, 0 AS change_number, 'live' AS method, 0 AS with_auth, \
           0 AS import_id, ({d}, fromUnixTimestamp64Milli(toInt64({d}) * 86400000 + 5000), \
           toFixedString(substring(pubkey, 1, 8), 8)) AS first, kind FROM (SELECT *, number FROM ({events})) \
           ARRAY JOIN [0, 1] AS r"
    )
    .replace("FROM numbers(30)", ", number FROM numbers(30)");
    let readings = format!(
        "SELECT 1 + number AS relay_url_id, fromUnixTimestamp64Milli(toInt64({d}) * 86400000) AS started_at, \
           'live' AS looks_at, [(0, 65535)] AS kinds, started_at + 3600 AS ended_at, 'interrupted' AS outcome, \
           'timeout' AS reason, 20 AS events_received, {d} AS insert_day FROM numbers(3)"
    );
    for (table, rows, columns) in [
        (
            "events",
            &events,
            "kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day",
        ),
        (
            "copy_changes",
            &copies,
            "created_at, id, relay_url_id, change_number, method, with_auth, import_id, first, kind",
        ),
        (
            "readings",
            &readings,
            "relay_url_id, started_at, looks_at, kinds, ended_at, outcome, reason, events_received, insert_day",
        ),
    ] {
        run(
            db,
            &format!("INSERT INTO {table} ({columns}) SELECT {columns} FROM ({rows})"),
        )
        .await;
        // The last event was on its way at midnight: its copy was written before, and it after.
        let written = match table {
            "events" => format!("{d} + (content = 'text 29')"),
            _ => d.to_string(),
        };
        let tray = format!(
            "INSERT INTO tray_{table} ({columns}, written) SELECT {columns}, {written} FROM ({rows})"
        );
        run(db, &tray).await;
    }
    run(
        db,
        &format!(
            "INSERT INTO checks (type, host, relay_url_id, at, written_by, status) \
             SELECT 'open', 1, 1 + number, fromUnixTimestamp64Milli(toInt64({d}) * 86400000), 1, 'ok' FROM numbers(3)"
        ),
    )
    .await;
    // The count of a day has its second as its number, and the newest row names all of them.
    run(
        db,
        &format!(
            "INSERT INTO relay_day SELECT 1 + number, 0, 202612, {d}, {d}, 10, 10 FROM numbers(3)"
        ),
    )
    .await;
    run(
        db,
        &format!(
            "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, ended) SELECT {d}, {d}, 1, 0, NULL, 0, \
               arrayConcat((SELECT argMax(numbers, number) FROM counted), [({d}, {d})]), now64(3)"
        ),
    )
    .await;
    let epoch = day.start_ms() + 3_600_000;
    let w = clock::now() - std::time::Duration::from_secs(86_400);
    db.postgres()
        .execute(
            "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) VALUES ($1, 'live', $2, $3, 30, 5)",
            &[&epoch, &w, &i32::try_from(d).unwrap()],
        )
        .await
        .unwrap();
}

/// An installation that worked on `days`, with two relays and a second address of the first.
async fn installation(days: &[Date]) -> TempDb {
    let db = TempDb::new().await;
    run(
        &db,
        "INSERT INTO relay_urls SELECT 1 + number, 'wss://r' || toString(number) || '.example', 'clearnet', 1, 1, 0, \
           now64(3), 'seed' FROM numbers(3)",
    )
    .await;
    run(
        &db,
        "INSERT INTO relay_of_url SELECT 1 + number, 1 + number % 2, 1, now64(3), 'operator' FROM numbers(3)",
    )
    .await;
    db.postgres()
        .batch_execute(
            "INSERT INTO host (name, network) VALUES ('example', 'clearnet'); \
             INSERT INTO relay_url (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
             SELECT 'wss://r' || n || '.example', 1, 1, 'clearnet', 'active', now(), now(), 'seed \\ with a tab' || chr(9) \
             FROM generate_series(0, 2) AS n",
        )
        .await
        .unwrap();
    for day in days {
        work(&db, *day).await;
    }
    db
}

/// Saves as the worker does in a night, but for the days of the tray, which stay.
async fn night(store: &Store, target: &Target, days: &[Date]) -> Result<Turn, Error> {
    for day in days {
        let turn = save::day(store, target, *day).await?;
        if turn != Turn::Done {
            return Ok(turn);
        }
    }
    let settings = vec![("bigbrotr.toml".to_owned(), b"[keep]\n".to_vec())];
    let turn = save::state(store, target, settings, Some(30)).await?;
    if turn != Turn::Done {
        return Ok(turn);
    }
    let due = match save::due(store, target, today()).await? {
        Due::These(these) => these,
        Due::Waits(why) => return Ok(Turn::Waits(why)),
    };
    for what in due {
        let turn = save::anew(store, target, what).await?;
        if turn != Turn::Done {
            return Ok(turn);
        }
    }
    Ok(Turn::Done)
}

/// What `act` gives, but a stop before its poll of the number `polls` drops it where it stands, as a kill does.
async fn stopped<T>(polls: usize, act: impl Future<Output = T>) -> Option<T> {
    let (mut act, mut left) = (pin!(act), polls);
    poll_fn(|cx| {
        if left == 0 {
            return Poll::Ready(None);
        }
        left -= 1;
        act.as_mut().poll(cx).map(Some)
    })
    .await
}

/// Runs `act` again and again, each time stopped a little later, until it ends. The number of the stops.
async fn through_stops<F: Future<Output = Result<Turn, Error>>>(act: impl Fn() -> F) -> usize {
    let (mut polls, mut stops) = (1, 0);
    loop {
        match stopped(polls, act()).await {
            Some(Ok(Turn::Done)) => return stops,
            None => stops += 1,
            // The session of the one before, which has the lock, ends a moment after it.
            Some(Ok(Turn::Waits(_) | Turn::More)) => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await
            }
            Some(Err(e)) => panic!("{e}"),
        }
        polls += polls / 2 + 1;
    }
}

// Property: a night that is stopped at many places and goes on has in the end a whole copy of each day, of each month, of each
// count and of the state, whose lists have every row of the record once and whose files are those that were written; nothing is
// left to save, and the next night makes no new copy of what did not change. Source of truth: the rows that the test wrote.
#[tokio::test]
async fn a_night_that_is_stopped_anywhere_saves_all() {
    let days = [3, 2, 1].map(|n| today().days_ago(n));
    let db = installation(&days).await;
    let folder = Folder::new(&db, "a");
    let target = folder.target();
    let stops = through_stops(|| night(db.store(), &target, &days)).await;
    assert!(stops > 10, "{stops}");

    let copies = folder.copies();
    let rows = |what: &str, table: &str| -> u64 {
        let of = copies.iter().filter(|(name, _)| name.starts_with(what));
        of.map(|(_, all)| all.last().unwrap().get(table).copied().unwrap_or(0))
            .sum()
    };
    // An event that came after midnight is in the copies of both days: with the rest of its epoch, and with those of its night.
    for (table, each, twice) in [
        ("events", 30, 2),
        ("copy_changes", 60, 0),
        ("readings", 3, 0),
    ] {
        assert_eq!(rows("days/", table), 3 * each + twice, "{table}");
        assert_eq!(rows("months/", table), 3 * each, "{table}");
    }
    assert_eq!(rows("months/checks", "checks"), 9);
    assert_eq!(rows("counts/", "relay_day"), 9);
    assert_eq!(
        copies
            .keys()
            .filter(|what| what.starts_with("counts/"))
            .count(),
        3
    );
    assert_eq!(rows("state", "relay_urls"), 3);
    for (what, all) in &copies {
        assert!(
            all.len() == 1 || what == "state",
            "{what}: {} copies",
            all.len()
        );
    }
    let checked = save::check(db.store(), &target).await.unwrap();
    assert_eq!(checked.damaged, [""; 0]);
    let due = save::due(db.store(), &target, today()).await;
    assert_eq!(due.unwrap(), Due::These(Vec::new()));

    // Only the state is new, and the days go, as every month was saved after them.
    let stays = |path: &String| !path.contains("/state/") && !path.contains("/days/");
    let before: Vec<String> = folder.files().into_iter().filter(stays).collect();
    assert_eq!(night(db.store(), &target, &days).await.unwrap(), Turn::Done);
    let mut after = folder.files();
    assert!(
        !after.iter().any(|path| path.contains("/days/")),
        "{after:?}"
    );
    after.retain(stays);
    assert_eq!(before, after);
}

// Property: at a target that has not the last state of this installation nothing is written, until a person lets go of the old
// one; nor by a clock that is before that state. Source of truth: the files of the folder.
#[tokio::test]
async fn nothing_goes_to_a_wrong_target() {
    let days = [today().days_ago(1)];
    let db = installation(&days).await;
    let (old, new) = (Folder::new(&db, "old"), Folder::new(&db, "new"));
    assert_eq!(
        night(db.store(), &old.target(), &days).await.unwrap(),
        Turn::Done
    );
    let waits = night(db.store(), &new.target(), &days).await.unwrap();
    assert!(
        matches!(&waits, Turn::Waits(Waits::Target(why)) if why.contains("not the target of yesterday")),
        "{waits:?}"
    );
    assert_eq!(new.files(), [""; 0]);
    save::new_target(db.store()).await.unwrap();
    assert_eq!(
        night(db.store(), &new.target(), &days).await.unwrap(),
        Turn::Done
    );

    // A clock that was wrong then or is now: what would be written now could lack what came in between.
    let before = new.contents();
    let ahead = "UPDATE installation SET saved_at = saved_at + interval '1 year'";
    db.postgres().execute(ahead, &[]).await.unwrap();
    let waits = night(db.store(), &new.target(), &days).await.unwrap();
    assert!(
        matches!(&waits, Turn::Waits(Waits::Target(why)) if why.contains("later than the clock")),
        "{waits:?}"
    );
    assert!(new.contents() == before);
}

// Property: when ClickHouse lost its disk and began again, no copy of the record before is touched, whatever came in since, by
// the worker and by a person, and it comes back whole. Source of truth: every byte at the target, and the sums of the old
// record.
#[tokio::test]
async fn a_record_that_lost_its_disk_eats_no_copy() {
    let days = [2, 1].map(|n| today().days_ago(n));
    let db = installation(&days).await;
    let folder = Folder::new(&db, "a");
    let target = folder.target();
    let had = all_rows(&db).await;
    assert_eq!(night(db.store(), &target, &days).await.unwrap(), Turn::Done);
    let (before, old) = (folder.contents(), save::nights(&target).await.unwrap());

    // `migrate` made the tables, and some work came in before anybody saw it. PostgreSQL is the one of before.
    let empty = TempDb::new().await;
    for table in ["events", "checks"] {
        let some = match table {
            "events" => {
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day) \
                         SELECT 1, SHA256('p'), 1792000001, SHA256('new'), SHA256('a') || SHA256('b'), [], 'text', 4, 20000"
            }
            _ => {
                "INSERT INTO checks (type, host, relay_url_id, at, written_by, status) SELECT 'dns', 1, 0, now64(3), 1, 'ok'"
            }
        };
        run(&empty, some).await;
    }
    let began_again = empty.store_beside(&db).await;
    let month = save::Month {
        table: "events",
        partition: 202_610,
    };
    for saved in [
        save::day(&began_again, &target, days[1]).await.map(drop),
        save::state(&began_again, &target, Vec::new(), Some(7))
            .await
            .map(drop),
        save::due(&began_again, &target, today()).await.map(drop),
        save::anew(&began_again, &target, save::What::Month(month))
            .await
            .map(drop),
        save::now(&began_again, &target, Vec::new(), false, |_| ())
            .await
            .map(drop),
        save::now(&began_again, &target, Vec::new(), true, |_| ())
            .await
            .map(drop),
    ] {
        let Err(Error::BackupRefused { reason, fix }) = saved else {
            panic!("{saved:?}");
        };
        assert!(
            reason.contains("not on the disk that was saved"),
            "{reason}"
        );
        assert!(fix.contains("init --restore"), "{fix}");
    }
    assert!(folder.contents() == before);
    let state = installation::saved_at(db.postgres()).await.unwrap();
    assert!(state.is_some(), "it still knows its target");

    let back = TempDb::new().await;
    let found = Restore::find(back.store(), &target, &old[0].installation, None).await;
    found.unwrap().begin(back.store(), &target).await.unwrap();
    // The disk of the new one goes too, in the middle of it: what was loaded there is not taken for loaded.
    let lost = empty.store_beside(&back).await;
    let goes_on = save::bring_back(&lost, &target).await;
    assert!(
        matches!(&goes_on, Err(Error::RestoreRefused { reason, .. }) if reason.contains("not on the disk")),
        "{goes_on:?}"
    );
    assert_eq!(
        save::bring_back(back.store(), &target).await.unwrap(),
        Turn::Done
    );
    assert_back(&had, all_rows(&back).await, &[]);
}

// Property: `backup check` names a file that is not what was written, and the copy of it is made again in the next night.
// Source of truth: the byte that the test changes.
#[tokio::test]
async fn a_damaged_copy_is_found_and_made_again() {
    let days = [today().days_ago(1)];
    let db = installation(&days).await;
    let folder = Folder::new(&db, "a");
    let target = folder.target();
    assert_eq!(night(db.store(), &target, &days).await.unwrap(), Turn::Done);
    let is_month = |p: &&String| p.contains("/months/events-2026") && p.ends_with(".parquet");
    let file = folder.files().iter().find(is_month).unwrap().clone();
    let mut bytes = std::fs::read(folder.0.join(&file)).unwrap();
    bytes[40] ^= 1;
    std::fs::write(folder.0.join(&file), bytes).unwrap();
    let checked = save::check(db.store(), &target).await.unwrap();
    assert_eq!(checked.damaged, [file]);
    let due = save::due(db.store(), &target, today()).await.unwrap();
    assert!(
        matches!(&due, Due::These(these) if these.len() == 1),
        "{due:?}"
    );
    assert_eq!(night(db.store(), &target, &days).await.unwrap(), Turn::Done);
    let checked = save::check(db.store(), &target).await.unwrap();
    assert_eq!(checked.damaged, [""; 0]);
}

/// Every row that a backup brings back, by table: how many and the sum over their values. A row that stands there twice and
/// joins with itself counts once; the results of a count that does not count are none.
async fn all_rows(db: &TempDb) -> BTreeMap<&'static str, (u64, String)> {
    let of = |engine| {
        let saved = TABLES.iter().filter(|t| t.saved != Saved::Again);
        saved.filter(move |t| t.engine == engine)
    };
    let columns: Vec<(String, String, String)> = db
        .clickhouse()
        .query(
            "SELECT table, any(engine), arrayStringConcat(groupArray('`' || name || '`'), ', ') FROM ( \
               SELECT c.table, t.engine, c.name FROM system.columns AS c \
               INNER JOIN system.tables AS t ON t.database = c.database AND t.name = c.table \
               WHERE c.database = currentDatabase() AND t.database = currentDatabase() \
               AND c.default_kind NOT IN ('ALIAS', 'EPHEMERAL') ORDER BY c.position) GROUP BY table",
        )
        .fetch_all()
        .await
        .unwrap();
    let sums = of(Engine::ClickHouse).map(|table| {
        let (name, engine, columns) = columns.iter().find(|(t, ..)| t == table.name).unwrap();
        let joined = if engine == "MergeTree" { "" } else { " FINAL" };
        let counts = match table.saved {
            Saved::Count => " WHERE number IN (SELECT number FROM counted_now)",
            _ => "",
        };
        format!(
            "SELECT '{name}', count(), toString(sum(cityHash64(toString(tuple({columns}))))) FROM `{name}`{joined}{counts}"
        )
    });
    let sums = sums.collect::<Vec<_>>().join(" UNION ALL ");
    let sums: Vec<(String, u64, String)> = db.clickhouse().query(&sums).fetch_all().await.unwrap();
    let texts = of(Engine::Postgres).map(|table| {
        let name = table.name;
        format!(
            "SELECT '{name}', count(*), coalesce(md5(string_agg(t::text, '|' ORDER BY t::text)), '') FROM \"{name}\" AS t"
        )
    });
    let texts = texts.collect::<Vec<_>>().join(" UNION ALL ");
    let texts = db.postgres().query(&texts, &[]).await.unwrap();
    let texts = texts.iter().map(|row| {
        let rows = u64::try_from(row.get::<_, i64>(1)).unwrap();
        (row.get(0), rows, row.get(2))
    });
    let all = sums.into_iter().chain(texts);
    let named = |name: String| TABLES.iter().find(|t| t.name == name).unwrap().name;
    all.map(|(name, rows, sum)| (named(name), (rows, sum)))
        .collect()
}

/// The tables that a restore changes itself: the work that waits, the version of the rules, and its own id.
const CHANGED: [&str; 4] = ["derived", "installation", "job", "rules_version"];

fn assert_back(
    before: &BTreeMap<&str, (u64, String)>,
    mut after: BTreeMap<&'static str, (u64, String)>,
    but: &[&'static str],
) {
    let mut before = before.clone();
    for table in CHANGED.iter().chain(but) {
        before.remove(table);
        after.remove(table);
    }
    assert_eq!(before, after);
}

/// An installation after two nights, yesterday and today, with what it had at each: the months were saved yesterday, but for
/// one, and the last day came since. A count goes on, whose rows count for nobody yet.
struct TwoNights {
    db: TempDb,
    folder: Folder,
    installation: String,
    yesterday: BTreeMap<&'static str, (u64, String)>,
    today: BTreeMap<&'static str, (u64, String)>,
}

/// What was saved today was saved yesterday. Returns the name of the installation at the target.
async fn was_yesterday(db: &TempDb, folder: &Folder) -> String {
    let (now, then) = (today().to_string(), today().days_ago(1).to_string());
    let copies: std::collections::BTreeSet<PathBuf> = (folder.files().iter())
        .map(|path| folder.0.join(path).parent().unwrap().to_owned())
        .collect();
    for copy in copies {
        let at = copy
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .replace(&now, &then);
        std::fs::rename(&copy, copy.with_file_name(at)).unwrap();
    }
    let renamed = db
        .postgres()
        .execute(
            "UPDATE installation SET saved_at = saved_at - interval '1 day'",
            &[],
        )
        .await;
    assert_eq!(renamed.unwrap(), 1);
    folder.files()[0].split('/').next().unwrap().to_owned()
}

async fn two_nights() -> TwoNights {
    let days = [4, 3, 2].map(|n| today().days_ago(n));
    let db = installation(&days).await;
    let folder = Folder::new(&db, "a");
    let target = folder.target();
    let version = db
        .postgres()
        .execute("UPDATE rules_version SET version = 41", &[])
        .await;
    assert_eq!(version.unwrap(), 1);
    let yesterday = all_rows(&db).await;
    assert_eq!(night(db.store(), &target, &days).await.unwrap(), Turn::Done);

    let installation = was_yesterday(&db, &folder).await;

    work(&db, today().days_ago(1)).await;
    run(
        &db,
        "INSERT INTO relay_day SELECT 7, 0, 202612, 20000, 4000000000, 10, 10",
    )
    .await;
    let at_last = all_rows(&db).await;
    let last = [today().days_ago(1)];
    assert_eq!(night(db.store(), &target, &last).await.unwrap(), Turn::Done);
    TwoNights {
        db,
        folder,
        installation,
        yesterday,
        today: at_last,
    }
}

/// A restore into a new installation, which is stopped at many places.
async fn restored(of: &TwoNights, to: Option<Date>) -> TempDb {
    let (db, target) = (TempDb::new().await, of.folder.target());
    let found = Restore::find(db.store(), &target, &of.installation, to).await;
    let found = found.unwrap();
    let begins = through_stops(async || {
        match found.begin(db.store(), &target).await {
            Ok(()) => Ok(Turn::Done),
            // The one before ended, and its answer was lost; or its session, with the lock, ends in a moment.
            Err(Error::RestoreRefused { reason, .. }) if reason.contains("goes on here") => {
                Ok(Turn::Done)
            }
            Err(Error::RestoreRefused { reason, .. })
                if reason.contains("is being made") || reason.ends_with("runs") =>
            {
                Ok(Turn::More)
            }
            Err(e) => Err(e),
        }
    })
    .await;
    let loads = through_stops(async || save::bring_back(db.store(), &target).await).await;
    assert!(begins > 10 && loads > 10, "{begins}, {loads}");
    db
}

// Property: of an installation that is gone, a new one gets every row back that it had in its last night, and none that came
// later; a restore that is stopped at many places loses none and makes none twice. Source of truth: a sum over every value of
// every row of each table, before the night and after the restore.
#[tokio::test]
async fn a_dead_machine_comes_back_as_of_its_last_night() {
    let all = two_nights().await;
    work(&all.db, today()).await;
    let later = save::day(all.db.store(), &all.folder.target(), today()).await;
    assert_eq!(later.unwrap(), Turn::Done);
    let db = restored(&all, None).await;
    assert_back(&all.today, all_rows(&db).await, &[]);
    assert_eq!(number(&db, "SELECT count() FROM not_read").await, 0);
    // The one of the backup, in the place of the 0 of `migrate`.
    let version = "SELECT version FROM rules_version";
    let version = db.postgres().query(version, &[]).await.unwrap();
    assert_eq!(version.iter().map(|r| r.get(0)).collect::<Vec<i64>>(), [41]);
    // The lists came with the events, and nothing but them is whole yet.
    assert_eq!(db.lists_differ().await[0], (0, 0));
    db.known_by_the_rule().await;
    let whole = "SELECT string_agg(tbl, ' ' ORDER BY tbl) FROM derived WHERE state = 'ok'";
    let whole = db.postgres().query_one(whole, &[]).await.unwrap();
    assert_eq!(whole.get::<_, Option<&str>>(0), Some("lists"));
    // Every read counts the second address with the first.
    let of_third = "SELECT toUInt64(relay_id) FROM relay_of_url_now WHERE relay_url_id = 3";
    assert_eq!(number(&db, of_third).await, 1);
    // It saves from now on as one of its own, beside the old one.
    let target = all.folder.target();
    assert_eq!(night(db.store(), &target, &[]).await.unwrap(), Turn::Done);
    assert_eq!(save::nights(&target).await.unwrap().len(), 2);
}

/// At the time `at`, collect wrote two events of the relay 1, and an import the second of them and one of its own: the work `n`
/// of a life. Gives the import, and the two.
async fn collect_and_an_import(db: &TempDb, n: usize, at: i64) -> (NonZeroU16, [Event; 2]) {
    let [own, both, of_import] = synthetic(6)[n * 3..][..3].to_vec().try_into().unwrap();
    let relay = RelayId(1);
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(0);
    for e in [&own, &both] {
        epoch.push(known_copy(e, relay, at - 1_000), Seen::New);
    }
    testkit::seal(&mut epoch, at, at - 300_000);
    testkit::commit(&mut writer, &mut epoch).await.unwrap();
    drop(writer);

    let writer = db.store().import_named(&format!("file{n}"), false).await;
    let mut writer = writer
        .unwrap()
        .with_clock(Arc::new(Manual::new(at + 1_000)));
    let (run, source) = (writer.run(), writer.own());
    let mut block = Block::default();
    for e in [&of_import, &both] {
        block.push_body(&known_copy(e, source, at));
        let change = PresenceChange {
            created_at: e.created_at,
            id: e.id,
            kind: e.kind,
            pubkey: Some(e.pubkey),
            seq: 0,
            method: Method::Import,
            noticed_ms: at,
        };
        block.push_change(change, source, Access::Anon);
    }
    let written = writer.block(block, |_| Checkpoint::new(), |_| ()).await;
    written.unwrap();
    writer.finish().await.unwrap();
    (run, [own, both])
}

/// `collect_and_an_import` on a day of before, as the tray has it.
async fn a_day_with_an_import(db: &TempDb, n: usize, day: Date) -> (NonZeroU16, [Event; 2]) {
    let of_day = collect_and_an_import(db, n, day.start_ms() + 3_600_000).await;
    // The engine says of a row of the tray on which day it came, and it has no clock but its own.
    for table in TRAY {
        let now = today().days();
        let then = format!(
            "INSERT INTO {table} SELECT * REPLACE (toUInt16({}) AS written) FROM {table} WHERE _partition_id = '{now}'",
            day.days()
        );
        run_all(
            db,
            [then, format!("ALTER TABLE {table} DROP PARTITION {now}")],
        )
        .await;
    }
    of_day
}

const TRAY: [&str; 3] = ["tray_events", "tray_copy_changes", "tray_readings"];

async fn run_all(db: &TempDb, all: [String; 2]) {
    for sql in all {
        run(db, &sql).await;
    }
}

/// Goes on with what is removed, as the worker does, until it is done or waits for collect.
async fn removes(store: &Store) -> Turn {
    loop {
        match door::go_on(store).await.unwrap() {
            Turn::More | Turn::Waits(Waits::Writers(_)) => {}
            turn => return turn,
        }
    }
}

/// A night of the worker: a day is saved, and leaves the tray when nothing needs it. The days that stay, and what the months
/// wait for.
async fn worker_night(db: &TempDb, target: &Target) -> (Vec<Date>, Turn) {
    let (store, mut stay) = (db.store(), Vec::new());
    for day in door::days(store).await.unwrap() {
        assert_eq!(save::day(store, target, day).await.unwrap(), Turn::Done);
        if !door::drop_day(store, day).await.unwrap() {
            stay.push(day);
        }
    }
    (stay, night(store, target, &[]).await.unwrap())
}

// Property: what a person removed is not there after a restore, wherever its work stood in the night that comes back: an import
// that was saved with its copies and then undone; one whose events waited for the next start of collect when their day was
// saved; and a pubkey. What collect has too is there, whole, and the number of the events that came is without those of the
// imports. No backup has ended while an import is undone, and once its events are gone its day is saved without them. Source of
// truth: the events that were written here.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_removed_is_not_there_after_a_restore() {
    let (db, days) = (installation(&[]).await, [2, 1].map(|n| today().days_ago(n)));
    let folder = Folder::new(&db, "a");
    let target = folder.target();
    let (first, old) = a_day_with_an_import(&db, 0, days[0]).await;
    let all = (Vec::new(), Turn::Done);
    assert_eq!(worker_night(&db, &target).await, all);
    let installation = was_yesterday(&db, &folder).await;
    let pubkey: PubKey = old[0].pubkey;
    for what in [What::Import(first), What::Pubkey(pubkey)] {
        door::ask(db.store(), what).await.unwrap();
    }
    assert_eq!(removes(db.store()).await, Turn::Done);
    let (second, new) = a_day_with_an_import(&db, 1, days[1]).await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut collect = db.store().collect_writers(lock).await.unwrap().live;
    collect.complete_journal().await.unwrap();
    door::ask(db.store(), What::Import(second)).await.unwrap();
    assert_eq!(removes(db.store()).await, Turn::Waits(Waits::CollectStart));
    let waits = (vec![days[1]], Turn::Waits(Waits::Undo));
    assert_eq!(worker_night(&db, &target).await, waits);
    // So no backup has ended, and a person who asks for one hears it.
    let now = save::now(db.store(), &target, Vec::new(), false, |_| ()).await;
    assert!(
        matches!(&now, Err(Error::BackupFailed { detail, .. }) if detail.contains("the months wait")),
        "{now:?}"
    );
    let ended = installation::ended_at(db.postgres()).await.unwrap();
    assert_eq!(ended, None);

    let there = TempDb::new().await;
    let found = Restore::find(there.store(), &target, &installation, None).await;
    found.unwrap().begin(there.store(), &target).await.unwrap();
    let back = save::bring_back(there.store(), &target).await;
    assert_eq!(back.unwrap(), Turn::Done);
    let back = "SELECT DISTINCT concat(lower(hex(e.id)), ' ', toString(c.relay_url_id)) AS back FROM events AS e \
                LEFT JOIN copy_changes AS c ON c.created_at = e.created_at AND c.id = e.id ORDER BY back";
    let back: Vec<String> = there.clickhouse().query(back).fetch_all().await.unwrap();
    let stays = old.iter().chain(&new).filter(|e| e.pubkey != pubkey);
    let mut stays = Vec::from_iter(stays.map(|e| format!("{} 1", hex::encode(e.id.0))));
    stays.sort_unstable();
    assert_eq!(back, stays);
    let said = Coordination::connect(&there.postgres_url()).await.unwrap();
    assert_eq!(said.stored().await.unwrap(), Some(4));

    let day = format!("days/{}", days[1]);
    let of_day = || folder.copies()[&day].last().unwrap()["events"];
    let before = of_day();
    drop(collect);
    assert_eq!(removes(db.store()).await, Turn::Done);
    assert_eq!(worker_night(&db, &target).await, all);
    assert_eq!(of_day(), before - 1);
}

// Property: a restore goes into engines that only `migrate` has filled. With one row of any work, also of the census alone, it
// is refused and changes nothing. Source of truth: every row of every table, before and after.
#[tokio::test]
async fn a_restore_never_joins_two_records() {
    let of = installation(&[today().days_ago(1)]).await;
    let folder = Folder::new(&of, "a");
    let target = folder.target();
    let saved = night(of.store(), &target, &[today().days_ago(1)]).await;
    assert_eq!(saved.unwrap(), Turn::Done);
    let name = save::nights(&target).await.unwrap().remove(0).installation;
    let db = TempDb::new().await;
    let found = Restore::find(db.store(), &target, &name, None).await;
    let found = found.unwrap();
    let check = "INSERT INTO checks (type, host, relay_url_id, at, written_by, status) SELECT 'dns', 1, 0, now64(3), 1, 'ok'";
    let reading = "INSERT INTO readings (relay_url_id, started_at, ended_at, outcome, reason) \
                   SELECT 1, now64(3), now64(3), 'interrupted', 'timeout'";
    for (table, row) in [("checks", check), ("readings", reading)] {
        run(&db, row).await;
        let before = all_rows(&db).await;
        let begun = found.begin(db.store(), &target).await;
        let again = Restore::find(db.store(), &target, &name, None).await;
        for refused in [begun, again.map(drop)] {
            assert!(
                matches!(&refused, Err(Error::RestoreRefused { reason, .. }) if reason.contains(table)),
                "{refused:?}"
            );
        }
        assert_eq!(before, all_rows(&db).await);
        run(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    found.begin(db.store(), &target).await.unwrap();
}

// Property: what a later version saved is refused and named, and nothing of it is loaded: a column, a table, and another form of
// the whole target. Source of truth: the lists that the test changes.
#[tokio::test]
async fn a_restore_refuses_what_it_does_not_know() {
    let of = installation(&[today().days_ago(1)]).await;
    let folder = Folder::new(&of, "a");
    let target = folder.target();
    let saved = night(of.store(), &target, &[today().days_ago(1)]).await;
    assert_eq!(saved.unwrap(), Turn::Done);
    let name = save::nights(&target).await.unwrap().remove(0).installation;
    let files = folder.files();
    let list = files
        .iter()
        .find(|p| p.contains("/state/") && p.ends_with("list.json"));
    let list = folder.0.join(list.unwrap());
    let text = std::fs::read_to_string(&list).unwrap();
    let db = TempDb::new().await;
    let before = all_rows(&db).await;
    let refused = async |named: &str| {
        let found = Restore::find(db.store(), &target, &name, None).await;
        let Err(Error::RestoreRefused { reason, .. }) = found.map(drop) else {
            panic!("{named} is not refused");
        };
        assert!(reason.contains(named), "{reason}");
        assert_eq!(before, all_rows(&db).await);
    };
    for (was, is, named) in [
        ("\"form\": 1", "\"form\": 2", "form 2"),
        ("\"table\": \"docs\"", "\"table\": \"later\"", "later"),
        ("\"network\"", "\"later_column\"", "later_column"),
    ] {
        assert!(text.contains(was), "{was}");
        std::fs::write(&list, text.replace(was, is)).unwrap();
        refused(named).await;
    }
    std::fs::write(&list, text).unwrap();
    let month = list.ancestors().nth(3).unwrap().join("months");
    std::fs::create_dir_all(month.join("later-202601/2026-02-01T031000Z")).unwrap();
    std::fs::write(
        month.join("later-202601/2026-02-01T031000Z/list.json"),
        "{}",
    )
    .unwrap();
    refused("later").await;
}

// Property: `--to` brings back an earlier night, with no row of a later one, and with the numbers of that night. Source of
// truth: the sums of that night.
#[tokio::test]
async fn an_earlier_night_comes_back_as_it_was() {
    let all = two_nights().await;
    let db = restored(&all, Some(today().days_ago(1))).await;
    // `counted` has one row more, which names the counts up to that night.
    assert_back(&all.yesterday, all_rows(&db).await, &["counted"]);
}

// Property: what comes in while a person makes a backup is in it whole or not at all. An epoch that was on its way at midnight
// has all its rows in the day before, so none comes back in halves; an event whose copy was not written yet when the copies
// were read does not come back, as no relay would have given it; and a relay that is entered meanwhile leaves no number that
// the new installation gives again. Source of truth: the two events that are planted here, and the ids in ClickHouse.
#[tokio::test]
async fn what_came_in_while_it_was_saved_is_whole_or_not_there() {
    let yesterday = today().days_ago(1);
    let of = installation(&[yesterday]).await;
    work(&of, today()).await;
    let plant = async |table: &str, name: &str, day: Date| {
        let (columns, values) = match table {
            "events" => (
                "kind, pubkey, created_at, id, sig, tags, content, content_len",
                format!(
                    "1, SHA256('p'), 1790000001, SHA256('{name}'), SHA256('a') || SHA256('b'), [], 'text', 4"
                ),
            ),
            _ => (
                "created_at, id, relay_url_id, change_number, method, with_auth, import_id, first, kind",
                format!(
                    "1790000001, SHA256('{name}'), 1, 0, 'live', 0, 0, \
                     ({}, now64(3), toFixedString(substring(SHA256('p'), 1, 8), 8)), 1",
                    day.days()
                ),
            ),
        };
        let (columns, values) = match table {
            "events" => (
                format!("{columns}, insert_day"),
                format!("{values}, {}", day.days()),
            ),
            _ => (columns.to_owned(), values),
        };
        for table in [table.to_owned(), format!("tray_{table}")] {
            run(
                &of,
                &format!("INSERT INTO {table} ({columns}) SELECT {values}"),
            )
            .await;
        }
    };
    plant("events", "alone", today()).await;
    let late = today().start_ms() - 1;
    let pg = of.postgres();
    let opens = "INSERT INTO open_epoch (epoch, writer) VALUES ($1, 'bulk')";
    pg.execute(opens, &[&late]).await.unwrap();

    let folder = Folder::new(&of, "a");
    let target = folder.target();
    let settings = vec![("bigbrotr.toml".to_owned(), b"[keep]\n".to_vec())];
    let backup = save::now(of.store(), &target, settings, false, |_| ());
    let writes = async {
        for n in 0..30 {
            let url = bigbrotr_core::url::canonical(&format!("wss://new{n}.example.com")).unwrap();
            of.store().relay_id(&url, "operator").await.unwrap();
        }
        for table in ["events", "copy_changes"] {
            plant(table, "late", yesterday).await;
        }
        let closes = "DELETE FROM open_epoch WHERE epoch = $1";
        pg.execute(closes, &[&late]).await.unwrap();
    };
    let (night, ()) = tokio::join!(backup, writes);
    assert_eq!(night.unwrap(), today());
    let time_of = |what: &str| {
        let list = |path: &String| path.contains(what) && path.ends_with("/list.json");
        let list = folder.files().into_iter().find(list).unwrap();
        list.rsplit('/').nth(1).unwrap().to_owned()
    };
    // Else nobody could say if the day was saved before the state or after it.
    assert!(time_of(&format!("/days/{}/", today())) < time_of("/state/"));

    let name = save::nights(&target).await.unwrap().remove(0).installation;
    let db = TempDb::new().await;
    let found = Restore::find(db.store(), &target, &name, None)
        .await
        .unwrap();
    found.begin(db.store(), &target).await.unwrap();
    let back = save::bring_back(db.store(), &target).await;
    assert_eq!(back.unwrap(), Turn::Done);
    assert_eq!(number(&db, "SELECT count() FROM events FINAL").await, 61);
    let alone = "SELECT count() FROM events WHERE id = SHA256('alone')";
    assert_eq!(number(&db, alone).await, 0);
    let last = number(&db, "SELECT toUInt64(max(id)) FROM relay_urls").await;
    let url = bigbrotr_core::url::canonical("wss://after.example.com").unwrap();
    let next = db.store().relay_id(&url, "operator").await.unwrap();
    assert!(u64::from(next.0) > last, "{next:?}, {last}");
}

// Property: a backup of now has all that came in today, whoever stored it: collect, live and back in time, an import, a restore,
// and the mend of a month and of the tray that were lost. So a machine that came back today is saved whole today. Source of
// truth: a sum over every value of the record, before the first backup.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_of_now_has_all_that_came_in_today() {
    let db = installation(&[today().days_ago(1)]).await;
    let at = unix_ms(clock::now());
    collect_and_an_import(&db, 0, at).await;
    let mut history = db.writers().await.bulk;
    let mut epoch = testkit::epoch(0);
    let old = &synthetic(6)[3];
    epoch.push(known_copy(old, RelayId(2), at), Seen::New);
    epoch.push_reading(testkit::heard(RelayId(2), at - 1_000, at));
    testkit::seal(&mut epoch, at, at);
    testkit::commit(&mut history, &mut epoch).await.unwrap();
    let record = async |db: &TempDb| {
        let mut all = all_rows(db).await;
        all.retain(|table, _| ["events", "copy_changes", "readings"].contains(table));
        all
    };
    let before = record(&db).await;
    assert_eq!(before["events"].0, 34);
    assert_eq!(db.not_in_the_tray(today()).await, []);

    let back_from = async |of: &TempDb| -> (Folder, TempDb) {
        let (folder, next) = (Folder::new(of, "a"), TempDb::new().await);
        let target = folder.target();
        let saved = save::now(of.store(), &target, Vec::new(), false, |_| ()).await;
        assert_eq!(saved.unwrap(), today());
        let name = save::nights(&target).await.unwrap().remove(0).installation;
        let found = Restore::find(next.store(), &target, &name, None).await;
        found.unwrap().begin(next.store(), &target).await.unwrap();
        let back = save::bring_back(next.store(), &target).await;
        assert_eq!(back.unwrap(), Turn::Done);
        assert_eq!(next.not_in_the_tray(today()).await, []);
        (folder, next)
    };
    let (folder, second) = back_from(&db).await;
    let (_folder, third) = back_from(&second).await;
    assert_eq!(record(&third).await, before);

    let of_today = format!(
        "SELECT toUInt64(any(_partition_id)) FROM events WHERE insert_day = {}",
        today().days()
    );
    let month = u32::try_from(number(&db, &of_today).await).unwrap();
    let day = u32::try_from(today().days()).unwrap();
    let lost = [("tray_events", day), ("events", month)];
    for (table, partition) in lost {
        let drop = format!("ALTER TABLE {table} DROP PARTITION ID '{partition}'");
        run(&db, &drop).await;
    }
    for (table, partition) in lost {
        let month = Month { table, partition };
        let came = save::mend(db.store(), Some(&folder.target()), month).await;
        assert!(!matches!(came.unwrap(), Mended::Waits(_)));
    }
    assert_eq!(db.not_in_the_tray(today()).await, []);
    assert_eq!(record(&db).await, before);

    // What is removed after it is in the copy, and what came after it is not.
    door::ask(db.store(), What::Pubkey(old.pubkey))
        .await
        .unwrap();
    assert_eq!(removes(db.store()).await, Turn::Done);
    let left = record(&db).await["events"].0;
    collect_and_an_import(&db, 1, at).await;
    let standing = save::standing(db.store(), &folder.target()).await.unwrap();
    assert!(left < 34 && standing.events > left, "{standing:?}");
    assert_eq!(standing.held, left);
}

// Property: a month of which the engine lost a part is whole again, from its own copy and the days since or the tray; also one
// of a result, one that adds its rows up, and a day of the tray itself. What was read against too few copies is read again, and
// events that are back need nothing more. It is never said to be whole when rows are lost: what came after its copy, or what has
// no copy. Then each copy whose event did not come back goes, and is told to the counts, and nothing else goes. Source of truth:
// the sums before the loss.
#[tokio::test]
async fn a_lost_month_comes_back() {
    let TwoNights {
        db, folder, today, ..
    } = two_nights().await;
    let target = folder.target();
    let lose = async |table: &'static str, partition: u32, target: Option<&Target>| -> Mended {
        let drop = format!("ALTER TABLE {table} DROP PARTITION ID '{partition}'");
        run(&db, &drop).await;
        let (month, mended) = (Month { table, partition }, RefCell::new(None));
        through_stops(async || {
            let came = save::mend(db.store(), target, month).await?;
            let turn = match &came {
                Mended::Waits(why) => Turn::Waits(why.clone()),
                _ => Turn::Done,
            };
            mended.replace(Some(came));
            Ok(turn)
        })
        .await;
        mended.take().unwrap()
    };
    let yesterday = self::today().days_ago(1);
    let day = u32::try_from(yesterday.days()).unwrap();
    for (table, partition) in [
        ("events", 202_610),
        ("copy_changes", 2),
        ("relay_day", 202_612),
        ("tray_events", day),
    ] {
        assert_eq!(
            lose(table, partition, Some(&target)).await,
            Mended::Whole,
            "{table}"
        );
    }
    let of_day = format!(
        "SELECT uniqExact(id) FROM tray_events WHERE written = {day} AND insert_day = {day}"
    );
    assert_eq!(number(&db, &of_day).await, 30);
    // It came after the last night.
    let check = "INSERT INTO checks (type, host, relay_url_id, at, written_by, status) SELECT 'dns', 9, 0, now64(3), 1, 'ok'";
    run(&db, check).await;
    let this_month = number(&db, "SELECT toUInt64(toYYYYMM(now('UTC')))").await;
    let this_month = u32::try_from(this_month).unwrap();
    let of_now = lose("checks", this_month, Some(&target)).await;
    assert_eq!(of_now, Mended::InPart);
    assert_back(&today, all_rows(&db).await, &["not_read"]);
    assert_eq!(
        number(
            &db,
            "SELECT countIf(toYear(ended_to) < 2299 AND kinds[1] = (0, 0)) FROM not_read FINAL"
        )
        .await,
        1
    );

    assert_eq!(lose("events", 202_611, None).await, Mended::Whole);
    assert_back(&today, all_rows(&db).await, &["not_read"]);
    for table in ["tray_events", "tray_copy_changes", "tray_readings"] {
        run(
            &db,
            &format!("ALTER TABLE {table} DROP PARTITION ID '{day}'"),
        )
        .await;
    }
    assert_eq!(lose("events", 202_611, None).await, Mended::InPart);

    // The copies of what did not come back go, as no collect runs that knows these events.
    let before = all_rows(&db).await;
    let lost = number(&db, LONE).await;
    assert!(lost > 0);
    let stops = through_stops(async || door::go_on(db.store()).await).await;
    assert!(stops > 5, "{stops}");
    let after = all_rows(&db).await;
    assert_eq!(number(&db, LONE).await, 0);
    assert_eq!(number(&db, TAKEN).await, lost);
    assert_eq!(after["copy_changes"].0, before["copy_changes"].0 - lost);
    assert_eq!(after["events"], before["events"]);

    // Of the month of a table whose rows do not join with themselves no copy is good: what the engine still has stays.
    let files = folder.files();
    let of_checks = |path: &&String| path.contains("/months/checks-") && path.ends_with(".parquet");
    for path in files.iter().filter(of_checks) {
        damage(&folder, path);
    }
    let path = files.iter().find(of_checks).unwrap();
    let partition = path
        .split(['-', '/'])
        .find_map(|word| word.parse().ok().filter(|n| *n > 200_000));
    let (month, before) = (
        Month {
            table: "checks",
            partition: partition.unwrap(),
        },
        all_rows(&db).await,
    );
    let came = save::mend(db.store(), Some(&target), month).await;
    assert_eq!(came.unwrap(), Mended::InPart);
    assert_eq!(all_rows(&db).await["checks"], before["checks"]);
}

/// The copies whose event is not there.
const LONE: &str = "SELECT uniqExact(id, relay_url_id) FROM copy_changes \
                    WHERE (created_at, id) NOT IN (SELECT created_at, id FROM events)";
/// The copies that a removal took.
const TAKEN: &str = "SELECT uniqExact(id, relay_url_id) FROM removed_copies";

/// Writes another byte into the file at `path`.
fn damage(folder: &Folder, path: &str) {
    let file = folder.0.join(path);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[40] ^= 1;
    std::fs::write(&file, bytes).unwrap();
}

/// Puts a copy in the place of `path`, a file of the newest one, which is a second newer and equal: the one before is the
/// older good one. The path of the same file in it.
fn a_newer_one(folder: &Folder, path: &str) -> String {
    let (copy, name) = path.rsplit_once('/').unwrap();
    let time = copy.rsplit_once('T').unwrap().1;
    let newer = copy.replace(time, "235959Z");
    std::fs::create_dir(folder.0.join(&newer)).unwrap();
    for file in std::fs::read_dir(folder.0.join(copy)).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), folder.0.join(&newer).join(file.file_name())).unwrap();
    }
    format!("{newer}/{name}")
}

// Property: what a damaged copy does not give is told, with its times and kinds, and everything else comes back; also of a
// month whose copy is gone from the target. No copy says that an event is stored which did not come back. Source of truth: the
// files that the test changes, and the record itself.
#[tokio::test]
async fn what_a_damaged_copy_lacks_is_told() {
    let all = two_nights().await;
    let file = |what: &str| {
        let is_it =
            |p: &&String| p.contains(what) && p.contains("events") && p.ends_with(".parquet");
        all.folder.files().iter().find(is_it).unwrap().clone()
    };
    damage(&all.folder, &file("/months/events-202610"));
    damage(&all.folder, &file("/days/"));
    let gone = file("/months/events-202611");
    let gone = all.folder.0.join(gone.rsplitn(3, '/').nth(2).unwrap());
    std::fs::remove_dir_all(gone).unwrap();

    let db = restored(&all, None).await;
    let after = all_rows(&db).await;
    for table in ["checks", "relay_day", "relay_urls", "relay_url", "counted"] {
        assert_eq!(all.today[table], after[table], "{table}");
    }
    // A day had 30 events, and the two months had some of the others.
    assert!(
        after["events"].0 > 30 && after["events"].0 < 90,
        "{after:?}"
    );
    let told: Vec<(u64, u64, String)> = db
        .clickhouse()
        .query(
            "SELECT DISTINCT created_from, created_to, why FROM not_read ORDER BY created_from DESC",
        )
        .fetch_all()
        .await
        .unwrap();
    let why = || "copy damaged".to_owned();
    let (october, november) = (1_790_812_800, 1_793_491_200);
    let months = [(november, 1_796_083_200, why()), (october, november, why())];
    assert_eq!(told[..2], months);
    assert_eq!(told[2..], [(0, u64::MAX, why())]);

    assert_eq!(number(&db, LONE).await, 0);
    assert!(number(&db, TAKEN).await > 0);
    let stays = format!(
        "SELECT uniqExact(id, relay_url_id) FROM {}.copy_changes WHERE (created_at, id) IN (SELECT created_at, id FROM events)",
        all.db.name()
    );
    assert_eq!(after["copy_changes"].0, number(&db, &stays).await);
    let standing = save::standing(db.store(), &all.folder.target()).await;
    let restored = standing.unwrap().restored.unwrap();
    assert_eq!(
        (restored.events, restored.came),
        (Some(all.today["events"].0), Some(after["events"].0))
    );
}

// Property: an older good copy takes the place of one that is damaged, of a month and of a whole night, and then nothing is
// lost. A night with no good copy changes nothing and names the file. Source of truth: the sums before, and the files that the
// test changes.
#[tokio::test]
async fn an_older_good_copy_takes_the_place_of_a_damaged_one() {
    let all = two_nights().await;
    let now = today().to_string();
    let file = |what: &str, name: &str| {
        let is_it = |p: &String| p.contains(what) && p.contains(name);
        all.folder.files().into_iter().find(is_it).unwrap()
    };
    let month = a_newer_one(&all.folder, &file("/months/events-202610", ".parquet"));
    damage(&all.folder, &month);
    let list = a_newer_one(&all.folder, &file(&format!("/state/{now}"), "list.json"));
    let text = std::fs::read(all.folder.0.join(&list)).unwrap();
    std::fs::write(all.folder.0.join(&list), &text[..text.len() / 2]).unwrap();

    let db = restored(&all, None).await;
    assert_back(&all.today, all_rows(&db).await, &[]);
    assert_eq!(number(&db, "SELECT count() FROM not_read").await, 0);

    // The one that is left of today, and then that of yesterday.
    let (target, of) = (all.folder.target(), &all.installation);
    let db = TempDb::new().await;
    let find = async || Restore::find(db.store(), &target, of, None).await;
    let left = file(&format!("/state/{now}"), "relay_urls");
    damage(&all.folder, &left);
    let plan = find().await.unwrap().plan;
    assert_eq!(plan.night, today().days_ago(1));
    let damaged = |path: &str| {
        path.split('/')
            .skip(1)
            .take(2)
            .collect::<Vec<_>>()
            .join("/")
    };
    assert_eq!(plan.damaged, [damaged(&left), damaged(&list)]);
    let last = file(&format!("/state/{}", today().days_ago(1)), "relay_urls");
    damage(&all.folder, &last);
    let refused = find().await.map(|found| found.plan);
    assert!(
        matches!(&refused, Err(Error::BackupNotFound { detail, .. }) if detail.contains(&last)),
        "{refused:?}"
    );
    assert_eq!(number(&db, "SELECT count() FROM relay_urls").await, 0);
}

// Property: a target that goes away in the middle of a restore, at whatever place, ends the run with a word that names it;
// nothing of what was half loaded passes for whole, and nothing that was not read for damaged: when it is there again, the
// next runs bring everything back. Source of truth: the sums before the last night.
#[tokio::test]
async fn a_target_that_goes_away_in_a_restore_is_waited_for() {
    let all = two_nights().await;
    let (db, target) = (TempDb::new().await, all.folder.target());
    let found = Restore::find(db.store(), &target, &all.installation, None).await;
    found.unwrap().begin(db.store(), &target).await.unwrap();
    let (here, away) = (all.folder.0.clone(), all.folder.0.with_extension("away"));
    let (mut polls, mut waited) = (1, 0);
    loop {
        let (mut act, mut polled) = (Box::pin(save::bring_back(db.store(), &target)), 0);
        let turn = poll_fn(|cx| {
            if polled == polls {
                std::fs::rename(&here, &away).unwrap();
            }
            polled += 1;
            act.as_mut().poll(cx)
        })
        .await
        .unwrap();
        drop(act);
        if away.exists() {
            std::fs::rename(&away, &here).unwrap();
        }
        match turn {
            Turn::Done => break,
            Turn::Waits(Waits::Target(why)) => {
                assert!(why.contains(target.shown()), "{why}");
                waited += 1;
            }
            other => panic!("{other:?}"),
        }
        polls += polls / 2 + 1;
    }
    assert!(waited > 5, "{waited}");
    assert_back(&all.today, all_rows(&db).await, &[]);
    assert_eq!(number(&db, "SELECT count() FROM not_read").await, 0);
}

// Property: an object store does all that a folder does: a night goes there, `backup` and `restore` say what is there, and a new
// installation gets it back. What came since is not in the copies, and nobody says that it is. Source of truth: what the record
// had, and the nights and months of it.
#[tokio::test]
async fn an_object_store_is_a_target_too() {
    let days = [2, 1].map(|n| today().days_ago(n));
    let of = installation(&days).await;
    let target = object_store(of.name()).await;
    let had = all_rows(&of).await;
    assert_eq!(night(of.store(), &target, &days).await.unwrap(), Turn::Done);

    let seen = save::standing(of.store(), &target).await.unwrap();
    let all = had["events"].0;
    assert_eq!((seen.events, seen.held), (all, all), "{seen:?}");
    assert_eq!(seen.held_to_ms, today().start_ms());
    assert_eq!((seen.nights, seen.oldest), (vec![today()], Some(today())));
    assert!(seen.lost.is_empty() && seen.damaged.is_empty() && seen.bytes > 0);

    let name = save::nights(&target).await.unwrap().remove(0).installation;
    let db = TempDb::new().await;
    let found = Restore::find(db.store(), &target, &name, None).await;
    let found = found.unwrap();
    let plan = &found.plan;
    assert_eq!((plan.night, plan.last), (today(), today().days_ago(1)));
    assert_eq!((plan.months, plan.days), (4, 2));
    let settings = [("bigbrotr.toml".to_owned(), b"[keep]\n".to_vec())];
    assert_eq!(found.settings, settings);
    found.begin(db.store(), &target).await.unwrap();
    let begun = save::restoring(db.store(), &target).await.unwrap().unwrap();
    assert!(begun.done == 0 && begun.all > 6, "{begun:?}");
    assert_eq!(
        save::bring_back(db.store(), &target).await.unwrap(),
        Turn::Done
    );
    assert_eq!(save::restoring(db.store(), &target).await.unwrap(), None);
    assert_back(&had, all_rows(&db).await, &[]);
}
