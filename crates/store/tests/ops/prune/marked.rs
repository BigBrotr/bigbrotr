//! `prune --marked --to lean|meta` (docs/spec/data.md#marked-level): which events it lowers, what it leaves, the
//! restart, and the room. Each event of the fixture has its reason written beside it, and the marks that the selection
//! reads are rows of `deletion` planted here, as docs/spec/statistics.md#deletion says that the day job writes them.

use bigbrotr_core::{Kind, PubKey};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_store::ops::prune::MarkedDoc;
use bigbrotr_store::pg::rows::job;

use super::*;
use crate::{received, relays};

/// The last closed insert day: that of the seal of the first epoch.
const D: i64 = SEAL_MS / DAY_MS;
/// The first second after it.
const END: i64 = (D + 1) * 86_400;

/// The first reason of a marked event, in the words of the document.
type Reason = Option<&'static str>;

/// The fixture: each event, how the first epoch stores it (`None`: it comes a day later), and its reason.
struct Case {
    e: Event,
    level: Option<Level>,
    reason: Reason,
}

/// The rows of `deletion` as `(tk, target, author, scope, del_ca)`.
type Request = (&'static str, Vec<u8>, [u8; 32], &'static str, u64);

fn at(m: &str, second: u64) -> u64 {
    month(m).start_s() + second
}

/// The events of four authors in three months, and the requests that name them. Author 0 deletes and expires, author 1
/// vanishes, author 2 vanishes from one relay alone, and author 3 is a key of this installation.
fn cases() -> (Vec<Case>, Vec<Request>) {
    let keys = keys();
    let pubkey = |k: usize| keys[k].x_only_public_key().0.to_byte_array();
    let event = |k: usize, at: u64, kind: u16, tags: &[&[&str]]| {
        let tags = tags
            .iter()
            .map(|t| t.iter().map(|s| (*s).to_owned()).collect());
        signed(
            &keys[k],
            at,
            Kind(kind),
            tags.collect(),
            format!("text {at}"),
        )
    };
    let (mut cases, mut requests): (Vec<Case>, Vec<Request>) = (Vec::new(), Vec::new());
    let mut add = |e: Event, reason: Reason| {
        cases.push(Case {
            e,
            level: Some(Level::Full),
            reason,
        });
    };
    let by_id = |e: &Event, k: usize| -> Request { ("e", e.id.0.to_vec(), pubkey(k), "", 1) };
    let topic: &[&str] = &["t", "topic"];

    // By id: of the author, and of another key, which NIP-09 gives no right.
    let deleted = event(0, at("2024-11", 1), 1, &[topic]);
    let of_another = event(0, at("2024-11", 2), 1, &[topic]);
    // An id that ends in a zero byte, which a text of a fixed length loses.
    let zero = (0..)
        .map(|n| event(0, at("2024-11", 100 + n), 1, &[topic]))
        .find(|e| e.id.0[31] == 0)
        .unwrap();
    requests.extend([by_id(&deleted, 0), by_id(&of_another, 1), by_id(&zero, 0)]);
    add(deleted, Some("deleted"));
    add(of_another, None);
    add(zero, Some("deleted"));

    // By coordinate, up to the time of the request: `d` with a colon, no `d`, and a replaceable kind.
    let coordinate = |kind: u16, d: &str| format!("{kind}:{}:{d}", hex::encode(pubkey(0)));
    for (n, kind, d, until, reason) in [
        (1, 30_023, Some("a:b"), 0, Some("deleted")),
        (2, 30_023, None, 5, Some("deleted")),
        (3, 10_002, None, 0, Some("deleted")),
        (4, 30_023, Some("newer"), -1, None),
    ] {
        let time = at("2024-12", n);
        let d_tag = ["d", d.unwrap_or_default()];
        let tags: Vec<&[&str]> = d.iter().map(|_| &d_tag[..]).chain([topic]).collect();
        let target = coordinate(kind, d.unwrap_or_default()).into_bytes();
        requests.push((
            "a",
            target,
            pubkey(0),
            "",
            time.checked_add_signed(until).unwrap(),
        ));
        add(event(0, time, kind, &tags), reason);
    }

    // By the tag `expiration`: the first one counts, as a number of up to 19 digits after the zeros.
    let (last, next) = ((END - 1).to_string(), END.to_string());
    for (n, (value, reason)) in (10..).zip([
        (last.as_str(), Some("expired")),
        (next.as_str(), None),
        ("007", Some("expired")),
        ("0", None),
        ("", None),
        ("+5", None),
        ("-5", None),
        ("1.5", None),
        ("soon", None),
        ("18446744073709551616", None),
    ]) {
        add(
            event(0, at("2024-12", n), 1, &[&["expiration", value], topic]),
            reason,
        );
    }
    let two = [
        &["expiration", next.as_str()][..],
        &["expiration", "9"],
        topic,
    ];
    add(event(0, at("2024-12", 30), 1, &two), None);
    // Two reasons count once, by the first.
    let both = event(0, at("2025-01", 1), 1, &[&["expiration", "9"], topic]);
    requests.push(by_id(&both, 0));
    add(both, Some("deleted"));

    // By a vanish: up to its time, and only one that asks every relay.
    let until = at("2025-01", 50);
    requests.push(("v", pubkey(1).to_vec(), pubkey(1), "", until));
    requests.push((
        "v",
        pubkey(2).to_vec(),
        pubkey(2),
        "wss://one.example.com",
        until,
    ));
    add(event(1, until, 1, &[topic]), Some("vanished"));
    add(event(1, until + 1, 1, &[topic]), None);
    add(event(2, until, 1, &[topic]), None);

    // The requests themselves, and what this installation signed.
    add(
        event(
            0,
            at("2025-01", 60),
            5,
            &[&["expiration", "9"], &["e", "aa"]],
        ),
        None,
    );
    add(
        event(1, at("2025-01", 40), 62, &[&["relay", "ALL_RELAYS"]]),
        None,
    );
    let own = event(
        3,
        at("2025-01", 61),
        30_166,
        &[&["d", "wss://x.example.com"], &["expiration", "9"]],
    );
    requests.push(by_id(&own, 3));
    add(own, None);

    // Stored below the target already; and an event that comes a day later.
    let poor = event(0, at("2025-01", 70), 1, &[&["expiration", "9"], topic]);
    let late = event(0, at("2025-01", 71), 1, &[&["expiration", "9"], topic]);
    cases.push(Case {
        e: poor,
        level: Some(Level::Meta),
        reason: Some("expired"),
    });
    cases.push(Case {
        e: late,
        level: None,
        reason: None,
    });
    (cases, requests)
}

/// `cases` in a record, with the table `deletion` of the closed day `D`.
async fn setup() -> (TempDb, Vec<Case>) {
    let db = TempDb::with_views().await;
    let (cases, requests) = cases();
    let relay = relays(&db, 1).await[0];
    for (number, day) in [(1, 0), (2, 1)] {
        let mut epoch = testkit::epoch(number);
        for case in cases.iter().filter(|c| c.level.is_none() == (day == 1)) {
            let policy = KindPolicy::all(case.level.unwrap_or(Level::Full));
            let copy = received(&case.e, relay, W_MS + day * DAY_MS, &policy).0;
            epoch.push(copy, Seen::New);
        }
        testkit::seal(&mut epoch, SEAL_MS + day * DAY_MS, W_MS + day * DAY_MS);
        db.writer().await.commit(&epoch).await.unwrap();
    }
    super::super::clean_stop(&db).await;
    for (tk, target, author, scope, until) in requests {
        db.clickhouse()
            .query(
                "INSERT INTO deletion (tk, target, author, scope, del_ca) \
                 SELECT ?, unhex(?), unhex(?), ?, ?",
            )
            .bind(tk)
            .bind(hex::encode(target))
            .bind(hex::encode(author))
            .bind(scope)
            .bind(until)
            .execute()
            .await
            .unwrap();
    }
    close(&db).await;
    let own = cases.iter().find(|c| c.e.kind.0 == 30_166).unwrap();
    let pg = db.postgres();
    pg.execute(
        "INSERT INTO own_events (publication, pubkey, addr, id, kind, created_at, event) \
         VALUES ('nip66', $1, '10166:', $2, 10166, 1, '')",
        &[&&own.e.pubkey.0[..], &&[7u8; 32][..]],
    )
    .await
    .unwrap();
    (db, cases)
}

/// The day job has written `deletion` up to the day `D`.
async fn close(db: &TempDb) {
    let day = i32::try_from(D).unwrap();
    db.postgres()
        .execute(
            "INSERT INTO derived (tbl, done_ins, state, updated) VALUES ('deletion', $1, 'ok', now())",
            &[&day],
        )
        .await
        .unwrap();
    db.clickhouse()
        .query(
            "INSERT INTO derived_state (tbl, done_ins, epoch, state, updated) \
             SELECT 'deletion', ?, 1, 'ok', now64(3)",
        )
        .bind(day)
        .execute()
        .await
        .unwrap();
}

/// Every row of `events` after the merge, whole, by its id.
async fn stored(db: &TempDb) -> BTreeMap<String, String> {
    db.clickhouse()
        .query(
            "SELECT lower(hex(id)), toJSONString(tuple(kind, hex(pubkey), created_at, hex(sig), tags, content, content_len, \
                                                       toString(level), ins, lowered)) FROM events FINAL",
        )
        .fetch_all::<(String, String)>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// What a lowered row of `e` at `to` holds in the form of `stored`, by docs/spec/data.md#levels. The tags are those of
/// the fixture: at `meta` the first `d` of an addressable event and the first `expiration` stay, two elements each.
fn lowered(e: &Event, to: &str) -> String {
    let first = |name: &str| {
        let tag = e.tags.iter().find(|t| t[0] == name);
        tag.map(|t| vec![t[0].clone(), t.get(1).cloned().unwrap_or_default()])
    };
    let tags: Vec<Vec<String>> = match to {
        "lean" => e.tags.clone(),
        _ => {
            let d = first("d").filter(|_| (30_000..40_000).contains(&e.kind.0));
            d.into_iter().chain(first("expiration")).collect()
        }
    };
    let sig = match to {
        "lean" => hex::encode_upper(e.sig),
        _ => "00".repeat(64),
    };
    let pubkey = hex::encode_upper(e.pubkey.0);
    serde_json::json!([
        e.kind.0,
        pubkey,
        e.created_at,
        sig,
        tags,
        "",
        e.content.len(),
        to,
        D,
        1
    ])
    .to_string()
}

/// `stored` as JSON values, so that the spelling of a number or of an escape is no difference.
fn values(rows: &BTreeMap<String, String>) -> BTreeMap<&str, serde_json::Value> {
    let value = |row: &String| {
        let row: serde_json::Value = serde_json::from_str(row).unwrap();
        match row {
            // ClickHouse can write a tuple as an object of its columns, in their order.
            serde_json::Value::Object(columns) => columns.into_iter().map(|(_, v)| v).collect(),
            other => other,
        }
    };
    rows.iter()
        .map(|(id, row)| (id.as_str(), value(row)))
        .collect()
}

/// The ids of the marked cases, those stored at `meta` with them.
fn marked_ids(cases: &[Case]) -> BTreeSet<String> {
    let marked = cases.iter().filter(|c| c.reason.is_some());
    marked.map(|c| hex::encode(c.e.id.0)).collect()
}

fn counts(cases: &[Case], bytes: u64) -> MarkedDoc {
    let of =
        |reason| u64::try_from(cases.iter().filter(|c| c.reason == Some(reason)).count()).unwrap();
    MarkedDoc {
        until: Some("2026-12-09".to_owned()),
        deleted: of("deleted"),
        expired: of("expired"),
        vanished: of("vanished"),
        compaction_bytes: bytes,
    }
}

/// Every statistics table gets rows, so that a change of one shows.
async fn fill_statistics(db: &TempDb) {
    for (table, (rows, _)) in kept_tables(db).await {
        if rows == 0 {
            random_rows(db, &table).await;
        }
    }
}

/// The statistics tables whose rows are of one author, with the column of the key, as docs/spec/data.md#stays-removed names
/// them.
const OF_AUTHOR: [(&str, &str); 9] = [
    ("author_day", "pk8"),
    ("author_kind", "pubkey"),
    ("author_relay", "pk8"),
    ("current", "pubkey"),
    ("deletion", "author"),
    ("list_span", "author"),
    ("selective_absence_author", "author"),
    ("write_relay_span", "pubkey"),
    ("zap_signer_month", "signer"),
];

/// Gives `author` one more row in each table of `OF_AUTHOR`, that of another author under this key. `deletion` has its
/// requests, and one more would mark an event.
async fn rows_of(db: &TempDb, author: PubKey) {
    let key = hex::encode(author.0);
    for (table, column) in OF_AUTHOR.into_iter().filter(|(t, _)| *t != "deletion") {
        let sql = format!(
            "INSERT INTO {table} SELECT * REPLACE (CAST(substring(unhex('{key}'), 1, length({column})), toTypeName({column})) \
             AS {column}) FROM {table} LIMIT 1"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

/// `kept_tables` without the rows of `author`, each of which is in a table of `OF_AUTHOR`.
async fn kept_but(db: &TempDb, author: PubKey) -> BTreeMap<String, (u64, u64)> {
    let mut kept = kept_tables(db).await;
    let key = hex::encode(author.0);
    for (table, column) in OF_AUTHOR {
        let sql = format!(
            "SELECT count(), sum(cityHash64(toString(tuple(*)))) FROM {table} WHERE NOT startsWith(unhex('{key}'), {column})"
        );
        let others: (u64, u64) = db.clickhouse().query(&sql).fetch_one().await.unwrap();
        let all = kept.insert(table.to_owned(), others).unwrap();
        assert!(
            0 < others.0 && others.0 < all.0,
            "{table}: {others:?} of {all:?}"
        );
    }
    kept
}

const PARTS: [i32; 3] = [202_411, 202_412, 202_501];

// prune::marked_form. Property: `--marked --to lean`, then `--to meta`, lowers exactly the events whose mark holds at
// the end of the last closed day, each for the reason beside it: not one that another author asked for, one newer than
// the request, one that expires a second later or whose `expiration` is no positive number of up to 19 digits, one of a
// vanish that names a relay, a request, an event of this installation, nor one that came a day later. A lowered row has
// the columns of its level and its first insert day; every other row of `events`, every sighting and every other table
// of the record is as before, column by column, and the marks of `bb.event` are the same. Source of truth: the reasons
// written in `cases`, docs/spec/data.md#marked-level and #levels, and the rows read before.
#[tokio::test]
async fn marked_form() {
    let (db, cases) = setup().await;
    fill_statistics(&db).await;
    let marks_sql = "SELECT toJSONString(tuple(id, deletion_requested, vanish_requested, expired)) FROM bb.event ORDER BY id";
    let marks_sql = marks_sql.replace("bb.event", &format!("{}.bb_event", db.name()));
    let marks_of =
        async || -> Vec<String> { db.clickhouse().query(&marks_sql).fetch_all().await.unwrap() };
    let (before, kept, shown) = (stored(&db).await, kept_tables(&db).await, marks_of().await);
    let sightings = sightings_rows(&db).await;
    let ids = marked_ids(&cases);

    for (to, level) in [(Poorer::Lean, "lean"), (Poorer::Meta, "meta")] {
        let doc = confirmed(db.store(), Action::Marked(to)).await;
        // The event that is at `meta` got its lowered row with the first run.
        let n = u64::try_from(ids.len()).unwrap() - u64::from(level == "meta");
        assert_eq!((doc.events, doc.rows), (Some(n), n));
        let mut want = before.clone();
        for case in cases.iter().filter(|c| c.reason.is_some()) {
            let level = if case.level == Some(Level::Meta) {
                "meta"
            } else {
                level
            };
            want.insert(hex::encode(case.e.id.0), lowered(&case.e, level));
        }
        let now = stored(&db).await;
        assert_eq!(values(&now), values(&want), "{level}");
        let changed: BTreeSet<String> = (now.iter())
            .filter(|(id, row)| before[*id] != **row)
            .map(|(id, _)| id.clone())
            .collect();
        assert_eq!(changed, ids);
        assert_eq!(kept_tables(&db).await, kept, "{level}");
        assert_eq!(marks_of().await, shown, "{level}");
        assert_eq!(sightings_rows(&db).await, sightings);
    }
}

// prune::marked_dry_run. Property: the plan counts the events of each reason, one with two reasons once, and the
// partitions, and writes nothing; with no confirmation and with another name the command is refused with exit 2 and
// changes nothing; before the first closed day no event is marked, and nothing is written with the confirmation either.
// Source of truth: the reasons written in `cases`; docs/spec/cli.md#prune; the bytes that `system.parts` has.
#[tokio::test]
async fn marked_dry_run() {
    let (db, cases) = setup().await;
    let (before, kept) = (record_rows(&db).await, kept_tables(&db).await);
    let doc = command(db.store(), &["--marked", "--to", "lean", "--dry-run"])
        .await
        .unwrap();
    let bytes: u64 = db
        .clickhouse()
        .query("SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase() AND table = 'events'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(doc.marked, Some(counts(&cases, bytes)));
    let n = u64::try_from(marked_ids(&cases).len()).unwrap();
    assert_eq!(
        (doc.events, doc.rows, doc.id, doc.dry_run),
        (Some(n), n, None, true)
    );
    assert_eq!(doc.months, PARTS.map(|p| u32::try_from(p).unwrap()));
    assert_eq!(
        (doc.what.as_str(), doc.to.as_deref()),
        ("level", Some("lean"))
    );

    for confirm in [None, Some("--confirm=mark")] {
        let flags: Vec<&str> = ["--marked", "--to", "meta"]
            .into_iter()
            .chain(confirm)
            .collect();
        let e = command(db.store(), &flags).await.unwrap_err();
        assert_eq!(e.exit_code(), 2, "{e}");
        let Error::PruneRefused { fix, .. } = e else {
            panic!("no refusal: {e}")
        };
        assert_eq!(fix, "bigbrotr prune --marked --to meta --confirm=marked");
    }
    db.postgres()
        .execute("DELETE FROM derived", &[])
        .await
        .unwrap();
    let doc = command(
        db.store(),
        &["--marked", "--to", "lean", "--confirm=marked"],
    )
    .await
    .unwrap();
    assert_eq!(
        (doc.events, doc.id, doc.marked),
        (Some(0), None, Some(MarkedDoc::default()))
    );
    assert!(forms_logged(&db).await.is_empty() && jobs(&db).await.is_empty());
    assert!(marked(&db).await.is_empty());
    assert_eq!(
        (record_rows(&db).await, kept_tables(&db).await),
        (before, kept)
    );
}

// Property: after a restore, which leaves `deletion` empty, `rebuilding` and with no day, the marks are not known until
// maintain has built the table again: the command, a dry run too, exits 1, names the table and changes nothing, so it
// never says that it lowered what is still whole. That is so whatever the job of the rebuild says, and with a table that
// is there again while its job waits. After the rebuild it lowers every marked event. Source of truth:
// docs/spec/statistics.md#lost-rows (the row that a restore writes), and the reasons in `cases`.
#[tokio::test]
async fn marks_wait_for_the_rebuild_of_deletion() {
    let (db, cases) = setup().await;
    let before = record_rows(&db).await;
    let rebuild = "rebuild:deletion".to_owned();
    let cause = serde_json::json!({ "cause": "restore" });
    let run = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    run("CREATE TABLE kept AS deletion").await;
    run("INSERT INTO kept SELECT * FROM deletion").await;
    run("TRUNCATE TABLE deletion").await;
    job::queue(db.postgres(), &[rebuild], &cause).await.unwrap();
    let day = i32::try_from(D).unwrap();
    let stands = async |state: &str, day: i32, job: &str| {
        let pg = db.postgres();
        let row = "UPDATE derived SET state = $1, done_ins = $2 WHERE tbl = 'deletion'";
        assert_eq!(pg.execute(row, &[&state, &day]).await.unwrap(), 1);
        pg.execute("UPDATE job SET state = $1", &[&job])
            .await
            .unwrap();
    };
    for (table, held, state) in [
        ("rebuilding", 0, "queued"),
        ("rebuilding", 0, "running"),
        ("rebuilding", 0, "failed"),
        ("rebuilding", 0, "done"),
        ("ok", day, "queued"),
    ] {
        stands(table, held, state).await;
        for flag in ["--dry-run", "--confirm=marked"] {
            let e = command(db.store(), &["--marked", "--to", "lean", flag])
                .await
                .unwrap_err();
            assert_eq!(e.exit_code(), 1, "{state} {flag}: {e}");
            assert!(e.to_string().contains("deletion"), "{e}");
        }
    }
    assert!(log(&db).await.is_empty());
    assert_eq!(record_rows(&db).await, before);

    run("INSERT INTO deletion SELECT * FROM kept").await;
    stands("ok", day, "done").await;
    let doc = confirmed(db.store(), Action::Marked(Poorer::Lean)).await;
    let n = u64::try_from(marked_ids(&cases).len()).unwrap();
    assert_eq!(doc.events, Some(n));
}

// prune::lower_by_keys. Property: the action is one row of `prune_log`, `done` at step 3 with the rows written, whose
// arguments name the level; it marks each partition of its events in `repeats` with the rows it wrote there, and leaves
// no key; at
// `meta` it queues the rebuild of `tags`, and at `lean`, where every tag stays, no job. `--id` of a lowered event then
// removes it as any other. Source of truth: docs/spec/data.md#marked-level ("The action"), the partitions of `cases`.
#[tokio::test]
async fn lower_by_keys() {
    let (db, cases) = setup().await;
    let in_part = |part: i32| {
        let marked = cases.iter().filter(|c| c.reason.is_some());
        let of = |c: &&Case| {
            let m = month(&format!("{}-{:02}", part / 100, part % 100));
            (m.start_s()..m.next().start_s()).contains(&c.e.created_at)
        };
        i64::try_from(marked.filter(of).count()).unwrap()
    };
    let written = async || -> Vec<(i32, i64)> {
        let rows = db.postgres().query(
            "SELECT part, rows FROM repeats WHERE tbl = 'events' ORDER BY part",
            &[],
        );
        rows.await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect()
    };
    let lean = confirmed(db.store(), Action::Marked(Poorer::Lean)).await;
    assert_eq!(lean.rebuilds, Vec::<String>::new());
    assert!(jobs(&db).await.is_empty());
    assert_eq!(written().await, PARTS.map(|p| (p, in_part(p))));
    assert_eq!(marked(&db).await, marks(&["events"], &PARTS));
    let meta = confirmed(db.store(), Action::Marked(Poorer::Meta)).await;
    assert_eq!(meta.rebuilds, ["rebuild:tags"]);
    let row = |to: &str| {
        let arg = format!(r#"{{"marked":true,"to":"{to}"}}"#);
        (
            "level".to_owned(),
            arg,
            "events".to_owned(),
            "done".to_owned(),
            3,
        )
    };
    assert_eq!(forms_logged(&db).await, [row("lean"), row("meta")]);
    let rows: Vec<u64> = log(&db).await.into_iter().map(|r| r.5).collect();
    let n = u64::try_from(marked_ids(&cases).len()).unwrap();
    assert_eq!(rows, [n, n - 1]);
    assert_eq!(keys_left(&db).await, 0);

    let doc = confirmed(db.store(), Action::Id(cases[0].e.id)).await;
    assert_eq!(doc.events, Some(1));
    assert!(
        !stored(&db)
            .await
            .contains_key(&hex::encode(cases[0].e.id.0))
    );
    doctor_clean(&db).await;
}

// Property: each statement of the command that reads the events, the requests or the keys runs in the workload `jobs`,
// so it takes neither the memory nor the cores of the writer beside it. The copy of the lowered rows is the write of
// `writer::level`, one partition at a time, and has no limits. Source of truth: docs/spec/flow.md#jobs-limits ("every
// read of the record by `prune`"), and the settings of each statement of the command in `system.query_log`.
#[tokio::test]
async fn marked_reads_under_the_limits_of_a_job() {
    let (db, _) = setup().await;
    let say = async |word: &str| {
        let sql = format!("SELECT '{word}'");
        let said: String = db.clickhouse().query(&sql).fetch_one().await.unwrap();
        assert_eq!(said, word);
    };
    say("begin").await;
    confirmed(db.store(), Action::Marked(Poorer::Lean)).await;
    say("end").await;
    let logged: Vec<(String, String)> = db
        .query_log(
            "SELECT query, Settings['workload'] FROM system.query_log WHERE type = 'QueryStart' \
             AND current_database = ? ORDER BY event_time_microseconds",
            1,
        )
        .await;
    let at = |word: &str| {
        let start = format!("SELECT '{word}'");
        (logged
            .iter()
            .position(|(query, _)| query.starts_with(&start)))
        .unwrap()
    };
    let reads = |query: &str| {
        !query.starts_with("INSERT INTO events ")
            && (query.starts_with("SELECT") || query.starts_with("INSERT"))
            && ["events", "deletion", "prune_keys"]
                .iter()
                .any(|table| query.contains(&format!("FROM {table} ")))
    };
    let of_command: Vec<&(String, String)> = (logged[at("begin")..at("end")].iter())
        .filter(|(query, _)| reads(query))
        .collect();
    for (query, workload) in &of_command {
        assert_eq!(workload, "jobs", "{query}");
    }
    for part in [
        "count() FROM deletion ",
        "countIf(reason = 'deleted')",
        "INSERT INTO prune_keys ",
        "SELECT count() FROM events FINAL ",
        "SELECT count() FROM prune_keys FINAL ",
    ] {
        assert!(
            of_command.iter().any(|(query, _)| query.contains(part)),
            "{part} is not in {of_command:#?}"
        );
    }
}

// prune::marked_of_an_author_with_millions_of_requests. Property: one author with 3 M requests to delete, 1.1 M of them of
// events of 1,000 seconds, is lowered whole inside a limit that holds neither the requests nor the keys, and so is the
// event of another author with the same first byte. Source of truth: the events written here, all of them named; the ids
// are SHA-256 as those of events are.
#[tokio::test]
async fn marked_of_an_author_with_millions_of_requests() {
    let db = TempDb::with_views().await;
    let (first, second) = (at("2024-11", 0), "ab".repeat(31) + "ff");
    let id = |of: &str| format!("substring(SHA256(concat({of}, toString(number))), 1, 32)");
    for (author, named, events) in [("ab".repeat(32), 3_000_000, 1_100_000), (second, 1, 1)] {
        let id = id(&format!("'{author}'"));
        for sql in [
            format!(
                "INSERT INTO deletion (tk, target, author, scope, del_ca) \
                 SELECT 'e', {id}, unhex('{author}'), '', 1 FROM numbers({named})"
            ),
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 1, unhex('{author}'), {first} + number % 1000, {id}, '', [], 'x', 1, 'full', {D} \
                 FROM numbers({events})"
            ),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
    }
    close(&db).await;
    // Small blocks: those of an insert alone would take the half of this limit.
    let small = db.store_limited(
        "max_memory_usage = 300000000, max_threads = 2, min_insert_block_size_rows = 100000",
    );
    let doc = confirmed(&small.await, Action::Marked(Poorer::Lean)).await;
    assert_eq!(doc.events, Some(1_100_001));
    let sql = "SELECT countIf(lowered = 1 AND level = 'lean') = count() AND count() = 1100001 FROM events FINAL";
    assert!(
        db.clickhouse()
            .query(sql)
            .fetch_one::<bool>()
            .await
            .unwrap()
    );
}

// prune::marked_twice_writes_nothing. Property: a second run finds nothing: no row of `events`, no key, no row of
// `prune_log` and no mark; neither does a run at `lean` after one at `meta`. Source of truth: the rows read before it.
#[tokio::test]
async fn marked_twice_writes_nothing() {
    let (db, _) = setup().await;
    merges(&db, "STOP").await;
    let all = async || {
        let rows: u64 = db
            .clickhouse()
            .query("SELECT count() FROM events")
            .fetch_one()
            .await
            .unwrap();
        (rows, log(&db).await, jobs(&db).await, marked(&db).await)
    };
    confirmed(db.store(), Action::Marked(Poorer::Meta)).await;
    let once = all().await;
    db.postgres().execute("DELETE FROM job", &[]).await.unwrap();
    for to in [Poorer::Meta, Poorer::Lean] {
        let doc = confirmed(db.store(), Action::Marked(to)).await;
        assert_eq!((doc.events, doc.rows, doc.id), (Some(0), 0, None));
    }
    let twice = all().await;
    assert_eq!((twice.0, &twice.1, &twice.3), (once.0, &once.1, &once.3));
    assert!(twice.2.is_empty(), "{:?}", twice.2);
    assert_eq!(keys_left(&db).await, 0);
}

// prune::lower_finishes_running_row. Property: a run that stopped at step 0 with a part of its keys ends with these
// keys, at the start of maintain and before the next command, which then lowers the rest under a row of its own; one
// that stopped at step 1 or 2 ends whole, and the next command finds nothing. After each the record is that of one run
// without a stop, no key is left, and every partition is marked for its compaction. Source of truth:
// docs/spec/data.md#marked-level (a
// `running` row at step 0), and a twin record lowered here without a stop.
#[tokio::test]
async fn lower_finishes_running_row() {
    let action = Action::Marked(Poorer::Meta);
    let (twin, cases) = setup().await;
    confirmed(twin.store(), action.clone()).await;
    let want = stored(&twin).await;
    let n = u64::try_from(marked_ids(&cases).len()).unwrap();
    let first = &cases[0].e;
    for (stop, by_start) in [(0, true), (0, false), (1, true), (2, false)] {
        let (db, _) = setup().await;
        prune::apply_with(db.store(), action.clone(), Hooks::killed(stop))
            .await
            .unwrap();
        if stop == 0 {
            db.clickhouse()
                .query(
                    "INSERT INTO prune_keys SELECT 1, kind, pubkey, created_at, id FROM events WHERE id = unhex(?)",
                )
                .bind(hex::encode(first.id.0))
                .execute()
                .await
                .unwrap();
        }
        if by_start {
            assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
        }
        let doc = confirmed(db.store(), action.clone()).await;
        assert_eq!(
            doc.finished,
            if by_start { vec![] } else { vec![1] },
            "{stop}"
        );
        let rest = if stop == 0 { n - 1 } else { 0 };
        assert_eq!((doc.events, doc.rows), (Some(rest), rest), "{stop}");
        let rows: Vec<u64> = log(&db).await.into_iter().map(|r| r.5).collect();
        assert_eq!(
            rows,
            if stop == 0 { vec![1, n - 1] } else { vec![n] },
            "{stop}"
        );
        assert_eq!(stored(&db).await, want, "{stop}");
        assert_eq!(keys_left(&db).await, 0, "{stop}");
        assert_eq!(marked(&db).await, marks(&["events"], &PARTS), "{stop}");
        doctor_clean(&db).await;
    }
}

// Property (restricted: a full disk): under the collection guard the command exits 1, also as a dry run, and writes no
// row; a run that has its keys stops with its row `running` and waits, beside the start of maintain; once the engine
// has room, the start ends it. Source of truth: docs/spec/flow.md#disk, docs/spec/data.md#marked-level ("The room").
#[tokio::test]
async fn lower_waits_for_room() {
    let (db, cases) = setup().await;
    let before = stored(&db).await;
    let action = Action::Marked(Poorer::Lean);
    db.refuse_inserts_under(u64::MAX / 2).await;
    for dry_run in [true, false] {
        let e = prune::apply(db.store(), action.clone(), Some("marked"), dry_run)
            .await
            .unwrap_err();
        assert!(matches!(e, Error::PruneNoRoom { .. }), "{e}");
        assert_eq!(e.exit_code(), 1);
        assert!(
            e.to_string()
                .contains("--marked for the rows that it writes"),
            "{e}"
        );
    }
    assert!(log(&db).await.is_empty());
    db.refuse_inserts_under(1).await;
    prune::apply_with(db.store(), action.clone(), Hooks::killed(1))
        .await
        .unwrap();
    db.refuse_inserts_under(u64::MAX / 2).await;
    assert!(prune::finish_running(db.store()).await.unwrap().is_empty());
    let (code, doc) = doctor(&db).await;
    let found: Vec<String> = doc.findings.iter().map(|f| f.detail.clone()).collect();
    assert_eq!(
        (code, found),
        (
            0,
            vec!["prune in progress: level marked → lean, step 1 of 3".to_owned()]
        )
    );
    assert_eq!(stored(&db).await, before);
    db.refuse_inserts_under(1).await;
    assert_eq!(prune::finish_running(db.store()).await.unwrap(), [1]);
    let changed = stored(&db)
        .await
        .iter()
        .filter(|(id, row)| before[*id] != **row)
        .count();
    assert_eq!(changed, marked_ids(&cases).len());
}

// Property: the call after the step that lowers fails, so the step is not in the log, though ClickHouse shows its rows. The
// run that goes on writes them again before it asks what is missing: with the parts of before gone each event
// is lowered all the same. Source of truth: a twin record lowered without a stop, and the parts that this test takes away.
#[tokio::test]
async fn lowered_rows_of_a_stopped_run_go_onto_the_disk() {
    let action = Action::Marked(Poorer::Meta);
    let (twin, _) = setup().await;
    confirmed(twin.store(), action.clone()).await;
    let (db, _) = setup().await;
    let run = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
    run(format!("SYSTEM STOP MERGES {}.events", db.name())).await;
    prune::apply_with(db.store(), action, Hooks::killed(2))
        .await
        .unwrap();
    let back = "INSERT INTO prune_log SELECT * REPLACE (1 AS step, updated + 1 AS updated) FROM prune_log FINAL";
    run(back.to_owned()).await;
    let lost: Vec<String> = db
        .clickhouse()
        .query("SELECT _part FROM events GROUP BY _part HAVING min(lowered) = 1")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(lost.len(), PARTS.len());
    let gone = async {
        for part in &lost {
            run(format!("ALTER TABLE events DROP PART '{part}'")).await;
        }
    };
    let ended = prune::finish_running_with(db.store(), Hooks::awaiting(2, gone)).await;
    assert_eq!(ended.unwrap(), [1]);
    assert_eq!(stored(&db).await, stored(&twin).await);
}

// The other half of `prune_keeps_statistics`. Property: after `--provenance`, `--marked` at both levels, `--kinds --to
// lean`, `--kinds` and `--id`, every statistics table and every table that a prune does not name equals its value before;
// the rows change only when maintain builds the table again. After `--author` each of them equals its value before
// without the rows of that author: none of these is left, and no row of another author is gone or changed. Source of
// truth: docs/spec/config.md#prune, docs/spec/data.md#stays-removed, and the tables that `system.tables` lists.
#[tokio::test]
async fn rewrites_keep_statistics() {
    let (db, cases) = setup().await;
    fill_statistics(&db).await;
    let author = cases[0].e.pubkey;
    rows_of(&db, author).await;
    let before = kept_tables(&db).await;
    assert!(before.values().all(|(rows, _)| *rows > 0));
    let others = kept_but(&db, author).await;
    let since = History::LiveOnly;
    let of_kind = |to| kinds("1", to, None, to.map_or(Level::Skip, |_| Level::Lean));
    for action in [
        Action::Provenance {
            month: month("2024-12"),
            since,
            sightings: Some(false),
        },
        Action::Marked(Poorer::Lean),
        Action::Marked(Poorer::Meta),
        of_kind(Some(Poorer::Lean)),
        of_kind(None),
        Action::Id(cases.iter().find(|c| c.e.kind.0 == 10_002).unwrap().e.id),
        Action::Author(author),
    ] {
        let doc = confirmed(db.store(), action.clone()).await;
        assert!(doc.rows > 0, "{action:?}");
        let want = match action {
            Action::Author(_) => &others,
            _ => &before,
        };
        assert_eq!(&kept_tables(&db).await, want, "{action:?}");
    }
}
