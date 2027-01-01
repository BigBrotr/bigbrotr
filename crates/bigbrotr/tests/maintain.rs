//! `bigbrotr maintain` as a process on the engines of compose.yaml: its endpoints and `bigbrotr health maintain`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::num::NonZeroU16;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, KindPolicy, Level, Method, verify};
use bigbrotr_replay::fixtures::{received, synthetic_at};
use bigbrotr_store::testkit::{Manual, TempDb, fresh_name};
use bigbrotr_store::upkeep::keep;
use bigbrotr_store::writer::{Block, Checkpoint, PresenceChange};
use serde_json::Value;

#[path = "maintain/backup.rs"]
mod backup;
mod common;

use common::proxy::Proxy;
use common::role::{
    Collect, clickhouse_admin_url, env, get, health, listening, no_role_at, wait_until,
};

/// `bigbrotr <args>` with the environment `env`, to its end.
fn bigbrotr(args: &[&str], env: &[(&str, String)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// A field of the status row of maintain, as text.
async fn field(db: &TempDb, sql: &str) -> Option<String> {
    let sql = format!("SELECT ({sql})::text FROM role_status WHERE role = 'maintain'");
    let row = db.postgres().query_opt(&sql, &[]).await.unwrap();
    row.and_then(|r| r.get(0))
}

// maintain::endpoints. Property: a maintain that runs is ready with its first tick still open (another session holds
// `alert_state`, which it reads): `/healthz` and `/readyz` answer 200, `health maintain` exits 0, and a scrape has a
// series per alert rule. After a tick that ClickHouse did not answer both say so, with the cause; with it back both are
// ready again. A second maintain on the port exits 1 with the address and writes no status row. After a clean stop `health
// maintain` exits 1. No answer holds a password. Source of truth: docs/spec/deploy.md#ready,
// docs/spec/cli.md#short-commands (`health`), the lock and the proxy of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn endpoints() {
    let db = TempDb::new().await;
    let url = clickhouse_admin_url(&db);
    let (login, rest) = url.split_once('@').unwrap();
    let (host, name) = rest.split_once('/').unwrap();
    let proxy = Proxy::to(host.to_owned()).await;
    let mut env = env(&db, &["wss://relay.example.org".to_owned()]);
    env.retain(|(k, _)| *k != "BIGBROTR_CLICKHOUSE_URL" && *k != "BB_TEST_HOSTS");
    env.push((
        "BIGBROTR_CLICKHOUSE_URL",
        format!("{login}@{}/{name}", proxy.addr),
    ));
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE alert_state")
        .await
        .unwrap();
    let maintain = Collect::role("maintain", &env, &[], Stdio::null());
    let at = listening(&maintain).await;
    let ready = Some((200, "ready\n".to_owned()));
    wait_until("maintain is ready", &maintain, || async {
        get(at, "/readyz").await == ready
    })
    .await;
    assert_eq!(get(at, "/healthz").await.unwrap().0, 200);
    assert_eq!(health("maintain", at), (Some(0), String::new()));
    db.postgres().batch_execute("COMMIT").await.unwrap();
    wait_until("the first tick", &maintain, || async {
        let scrape = get(at, "/metrics").await.unwrap().1;
        scrape.contains("bb_jobs_alerts_firing{")
    })
    .await;
    let (status, scrape) = get(at, "/metrics").await.unwrap();
    assert_eq!(status, 200);
    for series in [
        "bb_jobs_alerts_firing{alert=\"BackupLate\"} 0",
        "bb_jobs_notify_failed_total 0",
        "bb_jobs_heartbeat_sent_total 0",
    ] {
        assert!(scrape.lines().any(|l| l == series), "{series}: {scrape}");
    }

    let since = field(&db, "since").await;
    let mut taken = env.clone();
    taken.push(("BIGBROTR_METRICS_LISTEN", at.to_string()));
    let out = bigbrotr(&["maintain"], &taken);
    let said = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains(&at.to_string()), "{said}");
    assert_eq!(field(&db, "since").await, since);

    proxy.set(false);
    wait_until("not ready", &maintain, || async {
        get(at, "/readyz").await.unwrap().0 == 503
    })
    .await;
    let (_, reason) = get(at, "/readyz").await.unwrap();
    let (code, line) = health("maintain", at);
    assert_eq!(code, Some(1), "{line}");
    // The end of each line is the error of the connection that was cut, which the client words by its moment.
    for said in [&reason, &line] {
        let why = "maintain is not ready: ClickHouse does not answer: ";
        assert!(said.starts_with(why), "{said}");
    }
    assert!(
        !reason.contains(login.rsplit_once(':').unwrap().1),
        "{reason}"
    );
    assert_eq!(get(at, "/healthz").await.unwrap().0, 200);
    let down = "ClickHouse did not answer at the end of the tick";
    wait_until("the first tick without ClickHouse", &maintain, || async {
        maintain.count(down) == 1
    })
    .await;

    proxy.set(true);
    wait_until("ready again", &maintain, || async {
        get(at, "/readyz").await == ready
    })
    .await;
    assert_eq!(health("maintain", at).0, Some(0));

    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
    let row: Value =
        serde_json::from_str(&field(&db, "to_jsonb(role_status)").await.unwrap()).unwrap();
    assert_eq!(row["state"], "stopped");
    assert_eq!(health("maintain", at), no_role_at("maintain", at));
}

/// A command in the folder of an installation whose engines are those of `db`.
fn in_folder(folder: &Path, db: &TempDb, args: &[&str]) -> (Option<i32>, String) {
    let postgres = env(db, &[]);
    let postgres = postgres.iter().find(|(k, _)| *k == "BIGBROTR_POSTGRES_URL");
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .current_dir(folder)
        .env_remove("BIGBROTR_CONFIG")
        .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(db))
        .env("BIGBROTR_POSTGRES_URL", &postgres.unwrap().1)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].map(|said| String::from_utf8(said).unwrap());
    (out.status.code(), said.concat())
}

// Property: an installation made with every answer left as it is removes no event, however old: its rule is "all", it waits
// for no yes, and a maintain that has done the work of its nights leaves each event and each copy. Source of truth: the
// four events of this test, the oldest of eleven years ago.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn as_installed_it_removes_nothing() {
    let db = TempDb::new().await;
    Box::pin(events_of(&db, &[10, 400, 2_000, 4_000])).await;
    let pg = db.postgres();
    let closed = "UPDATE collect_stop SET clean = true";
    pg.batch_execute(closed).await.unwrap();
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    std::fs::create_dir(&folder).unwrap();
    for args in [&["init", "--yes", "--no-start"][..], &["apply"]] {
        let (code, said) = in_folder(&folder, &db, args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
        assert!(!said.contains("bigbrotr keep"), "{said}");
    }

    let mut env = env(&db, &[]);
    let others = [
        "BIGBROTR_CLICKHOUSE_URL",
        "BIGBROTR_CONFIG",
        "BB_TEST_HOSTS",
    ];
    env.retain(|(k, _)| !others.contains(k));
    env.push(("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&db)));
    let file = folder.join("bigbrotr.toml");
    env.push(("BIGBROTR_CONFIG", file.to_str().unwrap().to_owned()));
    let count = async |sql: &str| -> u64 { db.clickhouse().query(sql).fetch_one().await.unwrap() };
    let maintain = Collect::role("maintain", &env, &[], Stdio::null());
    wait_until("the count of all", &maintain, || async {
        let sql = "SELECT toUInt64(sum(events)) FROM kind_hour WHERE number IN (SELECT number FROM counted_now)";
        count(sql).await == 4
    })
    .await;
    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
    for table in ["events", "copy_changes"] {
        let sql = format!("SELECT count() FROM {table}");
        assert_eq!(count(&sql).await, 4, "{table}: {log}");
    }
    let (_, said) = in_folder(&folder, &db, &["keep", "--json"]);
    let doc: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(
        (&doc["in_force"]["events"], &doc["waits"]),
        (&"all".into(), &Value::Null)
    );
    std::fs::remove_dir_all(folder).unwrap();
}

// Property: a smaller `[keep]` takes nothing by `apply`, which says so and names the command of the yes; that command
// counts what would go; a code that is not the one of this change does nothing; the right one puts the rule in force, and
// says yes to no later change. Source of truth: the five events of this test, two of them older than three months, and the
// row `keep_rule`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_says_yes_to_one_change() {
    let db = TempDb::new().await;
    Box::pin(events_of(&db, &[10, 40, 70, 170, 200])).await;
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    std::fs::create_dir(&folder).unwrap();
    let good = |args: &[&str]| {
        let (code, said) = in_folder(&folder, &db, args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
        said
    };
    let doc = || serde_json::from_str::<Value>(&good(&["keep", "--json"])).unwrap();
    let set = |from: &str, to: &str| {
        let path = folder.join("bigbrotr.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        let [from, to] = [from, to].map(|keep| format!("events = \"{keep}\""));
        assert!(text.contains(&from), "{text}");
        std::fs::write(path, text.replace(&from, &to)).unwrap();
    };
    let left = async || -> (u64, i64) {
        let events = "SELECT count() FROM events";
        let events = db.clickhouse().query(events).fetch_one().await.unwrap();
        let floor = "SELECT floor FROM keep_rule";
        let floor = db.postgres().query_one(floor, &[]).await.unwrap().get(0);
        (events, floor)
    };

    good(&[
        "init",
        "--yes",
        "--no-start",
        "--keep",
        "all",
        "--relay",
        "wss://relay.example.org",
    ]);
    assert_eq!(doc()["waits"], Value::Null);
    set("all", "3mo");
    let said = good(&["apply"]);
    for words in ["older events", "Nothing was removed", "bigbrotr keep"] {
        assert!(said.contains(words), "{words}: {said}");
    }
    let asked = doc();
    assert_eq!(asked["in_force"]["events"], "all");
    assert_eq!(asked["file"]["events"], "3mo");
    let months = asked["waits"]["months"].as_array().unwrap();
    let events: u64 = months.iter().map(|m| m["events"].as_u64().unwrap()).sum();
    assert_eq!(events, 2, "{asked}");
    let code = asked["waits"]["code"].as_str().unwrap();

    let (exit, said) = in_folder(&folder, &db, &["keep", "--confirm=00000000"]);
    assert_eq!(exit, Some(2), "{said}");
    assert!(said.contains("for another change"), "{said}");
    assert_eq!(left().await, (5, 0));

    // No count was made yet, and what is not counted does not go.
    let said = good(&["keep", &format!("--confirm={code}")]);
    assert!(said.contains("goes after the next one"), "{said}");
    let is = doc();
    assert_eq!(
        (&is["in_force"]["events"], &is["waits"]),
        (&"3mo".into(), &Value::Null)
    );
    assert!(left().await.1 > 0);

    set("3mo", "5mo");
    good(&["apply"]);
    assert_eq!(doc()["in_force"]["events"], "5mo");
    set("5mo", "3mo");
    good(&["apply"]);
    let (exit, said) = in_folder(&folder, &db, &["keep", &format!("--confirm={code}")]);
    assert_eq!(exit, Some(2), "{said}");
    assert_eq!(doc()["in_force"]["events"], "5mo");
    std::fs::remove_dir_all(folder).unwrap();
}

/// Writes one event of `days` days ago for each of `ages`, with its copy, by an import of three days ago.
async fn events_of(db: &TempDb, ages: &[u64]) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let ago = now - Duration::from_secs(3 * 86_400);
    let at_ms = i64::try_from(ago.as_millis()).unwrap();
    let url = canonical("wss://relay.example.org").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let mut block = Block::default();
    for days in ages {
        for e in synthetic_at(1, now.as_secs() - days * 86_400) {
            let copy = received(e.to_json()).unwrap();
            let policy = KindPolicy::all(Level::Full);
            let event = verify::admit(&copy, &policy, 512 << 10, |_| None).unwrap();
            block.push_body(&event);
            let e = event.event();
            let change = PresenceChange {
                created_at: e.created_at,
                id: e.id,
                kind: e.kind,
                pubkey: Some(e.pubkey),
                seq: 0,
                method: Method::Import,
                noticed_ms: at_ms,
            };
            block.push_change(change, relay, Access::Anon);
        }
    }
    let first = Checkpoint::new();
    let writer = db.store().import(NonZeroU16::MIN, &first).await.unwrap();
    let mut writer = writer.with_clock(Arc::new(Manual::new(at_ms)));
    writer.block(block, |_| Checkpoint::new()).await.unwrap();
    writer.finish().await.unwrap();
}

// Property: a shorter `events` of `[keep]` in the file takes nothing from the record, also after a kill, until a person says yes to it
// by its code; then the maintain that runs takes what is older, by day, and the numbers of it stay. One below the floor
// stops maintain before anything. Source of truth: the five events of this test, two of them older than three
// months and the month in which these begin, which stays whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_file_takes_waits_for_a_yes() {
    let db = TempDb::new().await;
    Box::pin(events_of(&db, &[10, 40, 70, 170, 200])).await;
    let pg = db.postgres();
    let closed = "UPDATE collect_stop SET clean = true";
    pg.batch_execute(closed).await.unwrap();
    let mut env = env(&db, &["wss://relay.example.org".to_owned()]);
    env.retain(|(k, _)| *k != "BIGBROTR_CLICKHOUSE_URL" && *k != "BB_TEST_HOSTS");
    env.push(("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&db)));
    let path = &env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap().1;
    let text = std::fs::read_to_string(path).unwrap();
    let write = |keep: &str| {
        let keep = format!("[keep]\nevents = \"{keep}\"\n");
        std::fs::write(path, format!("{text}{keep}")).unwrap();
    };
    let count = async |sql: &str| -> u64 { db.clickhouse().query(sql).fetch_one().await.unwrap() };
    let events = "SELECT count() FROM events";
    let counted = "SELECT toUInt64(sum(events)) FROM kind_hour WHERE number IN (SELECT number FROM counted_now)";
    let kept = async |of: &str| field(&db, &format!("fields->'worker'->'kept'->{of}")).await;
    let start = || Collect::role("maintain", &env, &[], Stdio::null());

    let all = start();
    wait_until("the first rule", &all, || async {
        kept("'in_force'").await.is_some()
    })
    .await;
    assert_eq!(kept("'wish'").await.unwrap(), "null");
    all.kill();

    write("2 months");
    let out = bigbrotr(&["maintain"], &env);
    let said = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(2), "{said}");
    let floor = "the newest 3 months always stay";
    assert!(said.contains(floor), "{said}");

    write("3 months");
    start().kill();
    let maintain = start();
    wait_until("the wish", &maintain, || async {
        kept("'wish'").await.is_some_and(|wish| wish != "null")
    })
    .await;
    wait_until("the count of all", &maintain, || async {
        count(counted).await == 5
    })
    .await;
    assert_eq!(count(events).await, 5);
    assert_eq!(maintain.count("so the rule before it stays in force"), 1);
    let code = kept("'wish'->>'code'").await.unwrap();
    let now = SystemTime::now();
    assert!(!keep::yes(db.store(), "another", now).await.unwrap());
    assert!(keep::yes(db.store(), &code, now).await.unwrap());
    wait_until("the end of what is older", &maintain, || async {
        count(events).await == 3
    })
    .await;
    assert_eq!(count("SELECT count() FROM copy_changes").await, 3);
    // What is done once is not begun again.
    assert!(maintain.count("the text index is built") <= 1);
    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
    assert_eq!(count(counted).await, 5);
}

// maintain::prune_waits_for_its_release. Property: the commands beside the release of a cut import block of a real
// maintain, whose insert into `events` this test holds after its read: `prune --before` says that it waits for it, and
// waits on after a SIGKILL of maintain, as the insert runs on; then it removes the month, and no event of it comes back,
// also not after the next maintain has freed the number. `import` beside a held `prune_pause` says that it waits, and
// SIGINT ends it with exit 130 and the pause as it was. Source of truth: docs/spec/data.md#no-row-comes-back, the rows
// written and read here with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_waits_for_its_release() {
    let db = TempDb::new().await;
    let count = async || -> u64 {
        let rows = db.clickhouse().query("SELECT count() FROM events");
        rows.fetch_one().await.unwrap()
    };
    let is = async |sql: &str| -> bool {
        // The session is inside the transaction that holds the insert.
        let pg = db.postgres();
        pg.batch_execute("SELECT pg_stat_clear_snapshot()")
            .await
            .unwrap();
        let sql = format!("SELECT {sql}");
        pg.query_one(&sql, &[]).await.unwrap().get(0)
    };
    let holds = |key: &str, mode: &str| {
        format!(
            "EXISTS (SELECT FROM pg_locks l WHERE l.locktype = 'advisory' AND l.granted AND l.objsubid = 1 \
             AND l.mode = '{mode}' AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((l.classid::bigint << 32) | l.objid::bigint) = hashtext('{key}')::bigint)"
        )
    };
    let (day, number) = (20_700, 1_788_480_000_000_i64);
    let url = db.postgres_url();
    let login = url.split_once("//").unwrap().1.split_once('@').unwrap().0;
    let (user, password) = login.split_once(':').unwrap();
    let name = db.name();
    // The kind, the author, the second and the id of each body below, little-endian.
    let key = |n: u8| {
        let second = hex::encode((1_704_100_000 + u64::from(n)).to_le_bytes());
        let id = hex::encode([n + 1; 32]);
        format!("0100{}{second}{id}", "11".repeat(32))
    };
    let keys: String = (0..4).map(key).collect();
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch (epoch, writer, bodies) VALUES ({number}, 'import:7', 4); \
             INSERT INTO open_body (epoch, part, keys) VALUES ({number}, 0, decode('{keys}', 'hex')); \
             INSERT INTO job (name, state, started, checkpoint) VALUES ('import:7', 'running', now(), '{{}}'); \
             CREATE TABLE events_hold (n bigint PRIMARY KEY)"
        ))
        .await
        .unwrap();
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, unhex(repeat('11', 32)), 1704100000 + number, unhex(repeat(hex(toUInt8(number + 1)), 32)), \
             unhex(repeat('22', 64)), [], 'x', 1, 'full', {day} FROM numbers(4)"
        ),
        format!(
            "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) SELECT {number}, substring(id, 1, 8), kind, \
             created_at, substring(pubkey, 1, 4) FROM events"
        ),
        format!(
            "CREATE DICTIONARY events_hold (n UInt64, one UInt8 EXPRESSION 1) PRIMARY KEY n \
             SOURCE(POSTGRESQL(HOST 'postgres' PORT 5432 USER '{user}' PASSWORD '{password}' DB '{name}' \
             TABLE 'events_hold')) LAYOUT(DIRECT())"
        ),
        format!(
            "ALTER TABLE events ADD CONSTRAINT held CHECK dictHas('{name}.events_hold', toUInt64(kind)) >= 0"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let file = format!("{}/release_{name}.toml", env!("CARGO_TARGET_TMPDIR"));
    let of_file = "[collect]\nrelays = [\"wss://relay.example.com\"]\n[keep]\nevents = \"new\"\n[machine]\nmemory = \"6GB\"\n\
                   disk_free = \"1GB\"\n";
    std::fs::write(&file, of_file).unwrap();
    let mut env = env(&db, &["wss://relay.example.org".to_owned()]);
    env.retain(|(k, _)| {
        ![
            "BIGBROTR_CLICKHOUSE_URL",
            "BB_TEST_HOSTS",
            "BIGBROTR_CONFIG",
        ]
        .contains(k)
    });
    env.push(("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&db)));
    env.push(("BIGBROTR_CONFIG", file));
    let command = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
        command.args(args);
        Collect::run(command, &env, Stdio::null())
    };

    let held = db.postgres();
    held.batch_execute("BEGIN; LOCK TABLE events_hold")
        .await
        .unwrap();
    let maintain = Collect::role("maintain", &env, &[], Stdio::null());
    let waits = "EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock')";
    wait_until("the insert of the release", &maintain, async || {
        is(waits).await
    })
    .await;
    let prune = command(&["prune", "--before", "2024-02", "--confirm=2024-02"]);
    wait_until("the wait for the release", &prune, async || {
        prune.count("for a statement that writes stored rows again") > 0
    })
    .await;
    let copies = holds("copies", "ShareLock");
    assert!(is(&copies).await);
    maintain.signal("KILL").await;
    // The lock goes with the process, and the insert is still there.
    wait_until("the end of its lock", &prune, async || !is(&copies).await).await;
    assert!(!prune.ended() && count().await >= 4);
    held.batch_execute("COMMIT").await.unwrap();
    while !prune.ended() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Of a process that has ended: its own exit.
    let (status, log) = prune.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(count().await, 0, "{log}");
    let maintain = Collect::role("maintain", &env, &[], Stdio::null());
    wait_until("the release of the number", &maintain, async || {
        is("NOT EXISTS (SELECT FROM open_epoch)").await
    })
    .await;
    assert_eq!(count().await, 0, "{}", maintain.log());
    maintain.term().await;

    held.batch_execute("SELECT pg_advisory_lock(hashtext('prune_pause')::bigint)")
        .await
        .unwrap();
    let dump = format!("{}/release_{name}.jsonl", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(&dump, synthetic_at(1, 1_704_100_000)[0].to_json()).unwrap();
    let import = command(&["import", &dump]);
    wait_until("the wait of the import", &import, async || {
        import.count("the import waits for a prune") > 0
    })
    .await;
    let (status, log) = import.signal("INT").await;
    assert_eq!(status.code(), Some(130), "{log}");
    assert!(is(&holds("prune_pause", "ExclusiveLock")).await);
}
