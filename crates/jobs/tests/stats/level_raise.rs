//! The marks of a level raise and the rebuild that each brings (docs/spec/statistics.md#level-raise).

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Event, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_jobs::stats::rebuild;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit;

use crate::overlap::monthly_rows;
use crate::rig::{A, D, Ev, ONE, Rig, T, after, hex32};

/// The rows of `level_raise` of the table `of`: table, kind, state, late, the raise in Unix seconds, and whether it was
/// rebuilt.
async fn marks(rig: &Rig, of: &str) -> Vec<String> {
    let rows = rig
        .db
        .postgres()
        .query(
            "SELECT concat_ws(' ', tbl, kind, state, late, extract(epoch FROM raised)::bigint, \
                              (rebuilt_at IS NOT NULL)::text) \
             FROM level_raise WHERE tbl = $1 ORDER BY kind",
            &[&of],
        )
        .await
        .unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

/// Writes a `config_log` row of the second `at`.
async fn levels(rig: &Rig, at: u64, levels: &str) {
    rig.ch(&format!(
        "INSERT INTO config_log (at, config_hash, provenance, levels) \
         VALUES (toDateTime64({at}, 3, 'UTC'), unhex(repeat('00', 32)), 'all', '{levels}')"
    ))
    .await;
}

// Property: a `config_log` row that raises kind 5 from `meta` marks `deletion` as `waiting` with the time of that row,
// through a rule of the kind, a range or the default; a `skip` or an unreadable row between the two hides no raise; a
// raise of kind 30023 or kind 1 from `meta` and one of kind 62 from `lean` do not mark it, and no raise marks `current`. A
// mark is written once: a rebuilt one stays `done` at the next run, and a new raise makes it wait again and keeps the
// time of its last rebuild. A raise of `default` marks `facet_month` for every kind that is stored, all but the 10,000
// ephemeral ones. Source of truth: the rows of `config_log` written here, docs/spec/statistics.md#level-raise.
#[tokio::test]
async fn level_raise_marks() {
    let rig = Rig::new().await;
    levels(
        &rig,
        T,
        r#"{"1":"meta","30023":"meta","5":"meta","62":"lean","default":"full"}"#,
    )
    .await;
    rig.run(D).await;
    assert_eq!(marks(&rig, "deletion").await, Vec::<String>::new());
    levels(
        &rig,
        T + 1,
        r#"{"5":"meta","62":"full","default":"full","encrypted":"lean"}"#,
    )
    .await;
    rig.run(D).await;
    assert_eq!(
        marks(&rig, "deletion").await,
        Vec::<String>::new(),
        "kinds 1, 30023, 62"
    );

    levels(
        &rig,
        T + 2,
        r#"{"0-9":"lean","62":"skip","default":"meta","encrypted":"lean"}"#,
    )
    .await;
    rig.run(D).await;
    let raised = format!("deletion 5 waiting 0 {} false", T + 2);
    assert_eq!(marks(&rig, "deletion").await, [raised]);
    rig.pg("UPDATE level_raise SET state = 'done', rebuilt_at = now(), late = 4")
        .await;
    rig.run(D).await;
    let done = format!("deletion 5 done 4 {} true", T + 2);
    assert_eq!(marks(&rig, "deletion").await, std::slice::from_ref(&done));

    levels(&rig, T + 3, r#"{"default":"meta","regular":"meta"}"#).await;
    levels(&rig, T + 4, r#"{"5":"skip","default":"meta"}"#).await;
    levels(&rig, T + 5, "no levels").await;
    rig.run(D).await;
    assert_eq!(marks(&rig, "deletion").await, [done]);
    levels(&rig, T + 6, r#"{"default":"full"}"#).await;
    rig.run(D).await;
    let both = [
        format!("deletion 5 waiting 0 {} true", T + 6),
        format!("deletion 62 waiting 0 {} false", T + 6),
    ];
    assert_eq!(marks(&rig, "deletion").await, both);
    assert_eq!(marks(&rig, "current").await, Vec::<String>::new());
    let facet = marks(&rig, "facet_month").await;
    let of_default = facet
        .iter()
        .filter(|mark| mark.contains(&format!(" waiting 0 {} ", T + 6)));
    assert_eq!((facet.len(), of_default.count()), (55_536, 55_536));
}

// Property: a higher `content_max`, or none, marks `facet_month` for each kind that it limits and that is stored
// `full`, as the content of its larger events can come back; not for a kind that people read, nor for one below `full`.
// A lower limit, and the same one again, mark nothing. Source of truth: docs/spec/config.md#content-max, and the rows
// of
// `config_log` written here.
#[tokio::test]
async fn a_higher_content_max_is_a_raise() {
    let rig = Rig::new().await;
    let with = |most: &str| format!(r#"{{"0-9":"full","30078":"full",{most}"default":"skip"}}"#);
    for (n, most) in ["", r#""content_max":4096,"#, r#""content_max":1024,"#]
        .iter()
        .enumerate()
    {
        levels(&rig, T + u64::try_from(n).unwrap(), &with(most)).await;
    }
    rig.run(D).await;
    assert_eq!(marks(&rig, "facet_month").await, Vec::<String>::new());
    let marked = |at: u64| {
        // Of kinds 0 to 9, people read the content of 0, 1 and 9.
        let kinds = (2..=8).chain([30_078]);
        kinds
            .map(|k| format!("facet_month {k} waiting 0 {at} false"))
            .collect::<Vec<_>>()
    };
    levels(&rig, T + 3, &with(r#""content_max":2048,"#)).await;
    rig.run(D).await;
    assert_eq!(marks(&rig, "facet_month").await, marked(T + 3));
    levels(&rig, T + 4, &with("")).await;
    rig.run(D).await;
    assert_eq!(marks(&rig, "facet_month").await, marked(T + 4));
    assert_eq!(marks(&rig, "facet_day").await, Vec::<String>::new());
}

// Property: a raise of kind 1 from `lean` to `full` writes one mark, for `facet_month`, and one of kind 5 from `meta`
// writes one for `facet_month` and one for `facet_day` beside that of `deletion`; a raise with its mark is not marked again, and a lowered level
// marks nothing. One day after the raise the trigger rebuilds the three tables: an event whose richer row came meanwhile
// moves to its new level in the facet `level`, and stays in the cells of the other facets; every mark is `done`. Source
// of truth: docs/spec/statistics.md#level-raise, and the rows written here.
#[tokio::test]
async fn facet_month_marked() {
    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    let note = Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D);
    let request = Ev::new(5, &hex32(1, 1), T, &hex32(2, 2), D);
    rig.write(&[note.clone().level("lean"), request.clone().level("meta")])
        .await;
    let low = r#"{"1":"lean","5":"meta","7":"full","default":"lean","encrypted":"lean"}"#;
    levels(&rig, T, low).await;
    rig.run(D).await;
    for table in ["deletion", "facet_month"] {
        assert_eq!(marks(&rig, table).await, Vec::<String>::new());
    }
    let cells = "SELECT facet, kind, value, sum(events) FROM facet_month FINAL GROUP BY ALL ORDER BY facet, kind, value";
    // 2026-12-09 is a Wednesday.
    let with_levels = |note: &str, request: &str| {
        [
            "hour 1 48 1".to_owned(),
            "hour 5 48 1".to_owned(),
            format!("level 1 {note} 1"),
            format!("level 5 {request} 1"),
            "note 1 note 1".to_owned(),
            "size 1 1 1".to_owned(),
            "size 5 1 1".to_owned(),
        ]
    };
    assert_eq!(rig.read(cells).await, with_levels("lean", "meta"));

    let one = r#"{"1":"full","5":"meta","7":"lean","default":"lean","encrypted":"lean"}"#;
    levels(&rig, T + 1, one).await;
    rig.run(D).await;
    let first = format!("facet_month 1 waiting 0 {} false", T + 1);
    assert_eq!(marks(&rig, "facet_month").await, [first.as_str()]);
    assert_eq!(marks(&rig, "deletion").await, Vec::<String>::new());
    let five = r#"{"1":"full","5":"lean","7":"lean","default":"lean","encrypted":"lean"}"#;
    levels(&rig, T + 2, five).await;
    rig.run(D).await;
    let second = format!("facet_month 5 waiting 0 {} false", T + 2);
    assert_eq!(marks(&rig, "facet_month").await, [first, second]);
    for table in ["deletion", "facet_day"] {
        let mark = format!("{table} 5 waiting 0 {} false", T + 2);
        assert_eq!(marks(&rig, table).await, [mark]);
    }

    rig.write(&[note, request.level("lean")]).await;
    let report = rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    assert!(report.unwrap().failed.is_empty());
    assert_eq!(rig.read(cells).await, with_levels("full", "lean"));
    let left = "SELECT count(*) FROM level_raise WHERE state != 'done' OR rebuilt_at IS NULL";
    let left = rig.db.postgres().query_one(left, &[]).await.unwrap();
    assert_eq!(left.get::<_, i64>(0), 0);
    // The log has the epoch of the requests that it counted.
    let epochs = "SELECT array_agg(tbl ORDER BY tbl) FROM derived WHERE epoch > 3";
    let rebuilt = rig.db.postgres().query_one(epochs, &[]).await.unwrap();
    assert_eq!(
        rebuilt.get::<_, Vec<String>>(0),
        ["deletion", "deletion_log", "facet_day", "facet_month"]
    );
    let again = rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    assert!(again.is_none(), "{again:?}");
}

// Property (race): the marks of a raise and the end of their rebuild lock the rows of `level_raise` in the order in which
// an epoch transaction of collect adds its late rows, by kind. So a transaction that has the mark of a low kind takes
// each higher one while the job waits for the first, and neither ends in a deadlock. Source of truth: the deadlock check
// of PostgreSQL on two real transactions. The rows that stand there make the order of the plan another one: a raise of
// ten kinds, beside a hundred marks, comes out of a hash; the two marks that end lie on disk with the higher kind first.
#[tokio::test]
async fn raises_wait_in_no_cycle() {
    let rig = Rig::new().await;
    rig.write(&[Ev::new(5, &hex32(1, 1), T, &hex32(1, 2), D)])
        .await;
    let (mut epoch, connection) =
        tokio_postgres::connect(&rig.db.postgres_url(), tokio_postgres::NoTls)
            .await
            .unwrap();
    tokio::spawn(connection);
    let mut beside = async |table: &str, low: i32, job: Job| {
        let tx = epoch.transaction().await.unwrap();
        let first = "SELECT FROM level_raise WHERE tbl = $1 AND kind = $2 FOR UPDATE";
        assert_eq!(tx.execute(first, &[&table, &low]).await.unwrap(), 1);
        let job = async {
            match job {
                Job::Mark => drop(rig.run(D).await),
                Job::End => {
                    let report = rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
                    assert!(report.unwrap().failed.is_empty());
                }
            }
        };
        let later = async {
            let waits = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                         AND wait_event_type = 'Lock' AND query LIKE '%level_raise%'";
            let waiting = async || -> i64 {
                let row = rig.db.postgres().query_one(waits, &[]).await.unwrap();
                row.get(0)
            };
            while waiting().await == 0 {}
            let rest =
                "SELECT FROM level_raise WHERE tbl = $1 AND kind > $2 ORDER BY kind FOR UPDATE";
            let rest = tx.execute(rest, &[&table, &low]).await;
            assert!(rest.as_ref().is_ok_and(|n| *n > 0), "{table}: {rest:?}");
            tx.commit().await.unwrap();
        };
        Box::pin(async { tokio::join!(job, later) }).await;
    };

    rig.pg("INSERT INTO level_raise (tbl, kind, raised, state) \
         SELECT 'facet_month', kind, to_timestamp(0), 'done' FROM generate_series(0, 99) AS kind; \
         ANALYZE level_raise")
        .await;
    levels(&rig, T, r#"{"10-19":"meta","default":"full"}"#).await;
    levels(&rig, T + 1, r#"{"default":"full"}"#).await;
    beside("facet_month", 10, Job::Mark).await;

    rig.pg(
        "TRUNCATE level_raise; \
         INSERT INTO level_raise (tbl, kind, raised, state) \
         VALUES ('deletion', 62, to_timestamp(0), 'waiting'), ('deletion', 5, to_timestamp(0), 'waiting'); \
         ANALYZE level_raise",
    )
    .await;
    beside("deletion", 5, Job::End).await;
    let done = |kind: u16| format!("deletion {kind} done 0 0 true");
    assert_eq!(marks(&rig, "deletion").await, [done(5), done(62)]);
}

/// A job of maintain that writes `level_raise`.
enum Job {
    Mark,
    End,
}

// Property: a raise of kind 30023 from `meta` to `full` marks both tables of the tag facets; one of kind 30078 from
// `lean` to `full` brings no tag that was not there, so it marks `facet_month` only, whose facet `level` it changes; and
// `cited_day` has a mark for a kind that refers to events, kind 16 here, and for no other one.
// Source of truth: docs/spec/statistics.md#level-raise, and the rows of `config_log` written here.
#[tokio::test]
async fn facet_tables_marked() {
    let rig = Rig::new().await;
    let low = r#"{"16":"meta","30023":"meta","30078":"lean","default":"full"}"#;
    levels(&rig, T, low).await;
    let tags = r#"{"16":"lean","30023":"full","30078":"lean","default":"full"}"#;
    levels(&rig, T + 1, tags).await;
    levels(&rig, T + 2, r#"{"16":"lean","default":"full"}"#).await;
    rig.run(D).await;
    let mark = |table: &str, kind: u16, at: u64| format!("{table} {kind} waiting 0 {at} false");
    assert_eq!(
        marks(&rig, "facet_month").await,
        [
            mark("facet_month", 16, T + 1),
            mark("facet_month", 30_023, T + 1),
            mark("facet_month", 30_078, T + 2)
        ]
    );
    assert_eq!(
        marks(&rig, "facet_day").await,
        [
            mark("facet_day", 16, T + 1),
            mark("facet_day", 30_023, T + 1)
        ]
    );
    assert_eq!(
        marks(&rig, "cited_day").await,
        [mark("cited_day", 16, T + 1)]
    );
}

// Property: a raise of kind 1, 7 or 1984 from `meta` marks `author_counts`, whose counts read their tags; a raise of
// kind 3 from `meta`, or of kind 7 from `lean`, does not. Source of truth: docs/spec/statistics.md#level-raise, and the
// rows of `config_log` written here.
#[tokio::test]
async fn marks_author_counts() {
    let rig = Rig::new().await;
    levels(&rig, T, r#"{"3":"meta","7":"lean","default":"full"}"#).await;
    levels(&rig, T + 1, r#"{"default":"full"}"#).await;
    rig.run(D).await;
    assert_eq!(marks(&rig, "author_counts").await, [""; 0]);
    levels(&rig, T + 2, r#"{"7":"meta","default":"full"}"#).await;
    levels(&rig, T + 3, r#"{"default":"full"}"#).await;
    rig.run(D).await;
    let raised = format!("author_counts 7 waiting 0 {} false", T + 3);
    assert_eq!(marks(&rig, "author_counts").await, [raised.as_str()]);
    levels(
        &rig,
        T + 4,
        r#"{"1":"meta","1984":"meta","1111":"meta","default":"full"}"#,
    )
    .await;
    levels(&rig, T + 5, r#"{"1111":"meta","default":"lean"}"#).await;
    rig.run(D).await;
    let mark = |kind: u16| format!("author_counts {kind} waiting 0 {} false", T + 5);
    assert_eq!(
        marks(&rig, "author_counts").await,
        [mark(1), raised, mark(1984)]
    );
}

// Property: a raise of kinds 7 and 9735 from `meta` marks `author_counts` for the one and the three tables of the zap
// receipts for the other, and a raise from `lean` marks none of them. Before it a receipt is `unknown`, in no amount. One
// day after the raise each table is built again and its mark is `done`: it has what the richer rows say, and is the table
// that a day job makes of the same record. Source of truth: docs/spec/statistics.md#level-raise, the events written here,
// and a second record that had their tags from the start.
#[tokio::test]
async fn rebuild_v010_tables() {
    const TABLES: [&str; 4] = [
        "author_counts",
        "zap_invoice",
        "zap_month",
        "zap_signer_month",
    ];
    let [reaction, receipt] = [Ev::new(7, &hex32(1, 1), T, &hex32(1, 1), D), {
        let request = r#"{"kind":9734,"pubkey":"","tags":[["p","{p}"]]}"#;
        let p = hex32(2, 2);
        Ev::new(9735, &hex32(3, 3), T, &hex32(1, 2), D)
            .tag(&["p", &p])
            .tag(&["bolt11", "lnbc10n1pvjluez"])
            .tag(&["description", &request.replace("{p}", &p)])
    }];
    let events = [reaction.tag(&["p", &hex32(2, 2)]), receipt];
    let rows = async |rig: &Rig| {
        let mut rows = Vec::new();
        for table in TABLES {
            rows.push(crate::rebuild::rows(rig, table).await);
        }
        rows
    };
    let direct = Rig::new().await;
    direct.write(&events).await;
    direct.run(D).await;
    let want = rows(&direct).await;

    let rig = Rig::new().await;
    monthly_rows(&rig).await;
    let low = events.clone().map(|ev| Ev {
        tags: Vec::new(),
        level: "meta",
        ..ev
    });
    rig.write(&low).await;
    levels(&rig, T, r#"{"7":"meta","9735":"meta","default":"full"}"#).await;
    rig.run(D).await;
    let known = "SELECT receipts, invalid, unknown FROM zap_signer_month FINAL";
    assert_eq!(rig.read(known).await, ["0 0 1"]);
    assert_eq!(rig.read("SELECT count() FROM zap_month").await, ["0"]);
    levels(&rig, T + 1, r#"{"default":"lean"}"#).await;
    levels(&rig, T + 2, r#"{"default":"full"}"#).await;
    rig.run(D).await;
    for table in TABLES {
        let kind = if table == "author_counts" { 7 } else { 9735 };
        let mark = format!("{table} {kind} waiting 0 {} false", T + 1);
        assert_eq!(marks(&rig, table).await, [mark]);
    }
    rig.write(&events).await;
    assert_ne!(rows(&rig).await, want);
    let report = rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    assert!(report.unwrap().failed.is_empty());
    assert_eq!(rows(&rig).await, want);
    for table in TABLES {
        let mark = marks(&rig, table).await;
        assert!(
            mark[0].contains(" done ") && mark[0].ends_with(" true"),
            "{mark:?}"
        );
    }
}

// Property: richer rows that came after the rebuild of a mark queue nothing while that rebuild is six days old. At seven
// days, to the second, `deletion` is built again: it holds the targets of the richer request, as a rebuild of the same
// record from nothing gives them, `late` is 0 and nothing runs again. The mark of another kind stays as it is. Source of truth: docs/spec/statistics.md#level-raise, rule 4, the request written here, and a
// second record.
#[tokio::test]
async fn late_rebuild_after_7_days() {
    let rows = "SELECT * EXCEPT hit FROM deletion FINAL ORDER BY ALL";
    let request = |level: &'static str| {
        let e = Ev::new(5, &hex32(1, 1), T, &hex32(2, 2), D).level(level);
        let targets = [hex32(3, 3), hex32(3, 4)];
        let tags = if level == "meta" { &[][..] } else { &targets };
        tags.iter().fold(e, |e, id| e.tag(&["e", id]))
    };
    let rig = crate::rebuild::rig().await;
    rig.write(&[
        request("meta"),
        Ev::new(1, &hex32(1, 1), T, &hex32(3, 3), D),
    ])
    .await;
    rig.run(D).await;
    assert_eq!(rig.read(rows).await, [""; 0]);
    rig.write(&[request("full")]).await;
    let secs = |day: i32| {
        let at = after(day).duration_since(std::time::UNIX_EPOCH);
        at.unwrap().as_secs()
    };
    rig.pg(&format!(
        "INSERT INTO level_raise (tbl, kind, raised, state, late, rebuilt_at) VALUES \
         ('deletion', 5, to_timestamp({T}), 'done', 3, to_timestamp({})), \
         ('deletion', 62, to_timestamp({T}), 'done', 0, to_timestamp({}))",
        secs(D - 6),
        secs(D - 6)
    ))
    .await;
    let trigger = async || rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    let mark = |kind: u16, late: u32| format!("deletion {kind} done {late} {T} true");
    assert!(trigger().await.is_none());
    rig.pg(
        "UPDATE level_raise SET rebuilt_at = rebuilt_at - interval '1 day' + interval '1 second'",
    )
    .await;
    assert!(trigger().await.is_none());
    assert_eq!(marks(&rig, "deletion").await, [mark(5, 3), mark(62, 0)]);

    rig.pg("UPDATE level_raise SET rebuilt_at = rebuilt_at - interval '1 second'")
        .await;
    assert!(trigger().await.unwrap().failed.is_empty());
    assert_eq!(marks(&rig, "deletion").await, [mark(5, 0), mark(62, 0)]);
    let fresh = Rig::new().await;
    fresh
        .write(&[
            request("full"),
            Ev::new(1, &hex32(1, 1), T, &hex32(3, 3), D),
        ])
        .await;
    fresh.run(D).await;
    let got = rig.read(rows).await;
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got, fresh.read(rows).await);
    assert!(trigger().await.is_none());
}

// Property: with no mark of a raise, the end of a refetch of kind 5 or 62 has `deletion` built again at the next check,
// once, with the targets of the request that is richer now. A refetch that runs or was cancelled, and one of another
// kind, bring no rebuild. Source of truth: docs/spec/statistics.md#level-raise, rule 5, and the requests written here.
#[tokio::test]
async fn deletion_follows_a_refetch() {
    let rig = crate::rebuild::rig().await;
    let request = |n: u64, kind: u16| Ev::new(kind, &hex32(1, n), T, &hex32(2, n), D);
    let (deletion, vanish) = (request(1, 5), request(2, 62));
    rig.write(&[deletion.clone().level("meta"), vanish.clone().level("meta")])
        .await;
    rig.run(D).await;
    let refetch = async |kind: u16, state: &str| {
        rig.pg(&format!(
            "INSERT INTO job (name, state, started, ended) VALUES ('refetch:{kind}', '{state}', now(), \
             CASE '{state}' WHEN 'running' THEN NULL ELSE now() END)"
        ))
        .await;
    };
    let trigger = async || rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    let targets = async || {
        rig.read("SELECT concat(tk, ':', scope, ':', lower(hex(target))) FROM deletion ORDER BY tk")
            .await
    };
    rig.write(&[deletion.tag(&["e", &hex32(3, 3)])]).await;
    for (kind, state) in [(9, "done"), (5, "failed"), (5, "running")] {
        refetch(kind, state).await;
        assert!(trigger().await.is_none(), "{kind} {state}");
    }
    refetch(5, "done").await;
    assert!(trigger().await.unwrap().failed.is_empty());
    let deleted = format!("e::{}", hex32(3, 3));
    // a vanish with no relay tag marks nothing
    let vanished = |scope: &str| format!("v:{scope}:{}", hex32(1, 2));
    assert_eq!(targets().await, [deleted.clone(), vanished("none")]);
    assert!(trigger().await.is_none());

    rig.write(&[vanish.tag(&["relay", "ALL_RELAYS"])]).await;
    refetch(62, "done").await;
    assert!(trigger().await.is_some());
    assert_eq!(targets().await, [deleted, vanished("")]);
    assert!(trigger().await.is_none());
}

// Property: the numbers over the tags of a reaction, those of its target and of the author that it names, are 0 in the
// tables while the reaction is stored at `meta`, and a zap receipt is one of the unknown ones; the end of their refetch
// has these tables built again, once. Source of truth: docs/spec/statistics.md#level-raise, rule 5, and the reaction
// and the receipt with no invoice written here.
#[tokio::test]
async fn counts_follow_a_refetch() {
    let rig = crate::rebuild::rig().await;
    let (event, author) = (hex32(3, 3), hex32(4, 4));
    let reaction = Ev::new(7, &hex32(1, 1), T, &hex32(2, 1), D);
    let receipt = Ev::new(9735, &hex32(5, 5), T, &hex32(2, 2), D);
    rig.write(&[
        reaction.clone().level("meta"),
        receipt.clone().level("meta"),
    ])
    .await;
    rig.run(D).await;
    let trigger = async || rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    let counts = async || {
        let rows = rig.read(
            "SELECT concat('counts:', lower(hex(pubkey)), ':', toString(reactions_recd)) AS row FROM author_counts FINAL \
             WHERE reactions_recd > 0 UNION ALL \
             SELECT concat('cited:', lower(hex(target)), ':', toString(reactions)) AS row FROM cited_day FINAL \
             WHERE ref = 'any' UNION ALL \
             SELECT concat('zaps:', toString(sum(unknown)), ' unknown, ', toString(sum(invalid)), ' invalid') AS row \
             FROM zap_signer_month FINAL",
        );
        let mut rows = rows.await;
        rows.sort_unstable();
        rows
    };
    assert_eq!(counts().await, ["zaps:1 unknown, 0 invalid"]);
    let full = reaction.tag(&["e", &event]).tag(&["p", &author]).text("+");
    let paid = receipt.tag(&["p", &author]).tag(&["bolt11", "none"]);
    rig.write(&[full, paid]).await;
    assert!(trigger().await.is_none(), "no refetch has ended");
    rig.pg(
        "INSERT INTO job (name, state, started, ended) VALUES ('refetch:7', 'done', now(), now()), \
         ('refetch:9735', 'done', now(), now())",
    )
    .await;
    assert!(trigger().await.unwrap().failed.is_empty());
    let want = [
        format!("cited:{event}:1"),
        format!("counts:{author}:1"),
        "zaps:0 unknown, 1 invalid".to_owned(),
    ];
    assert_eq!(counts().await, want);
    assert!(trigger().await.is_none());
}

/// The live copy of `e` that relay 1 served at `recv_ms`, kept at `level`.
fn live(e: &Event, recv_ms: i64, level: Level) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let received = Received {
        relay: RelayId(1),
        session: SessionId(1),
        method: Method::Live,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&received, &KindPolicy::all(level), 1 << 20, |_| None).unwrap()
}

// Property: an event stored at `lean` whose `Unsure` copy at `full` comes on the next insert day is new on its first day
// only: after the merge that keeps the richer row, each counting table of the day job has on the second day the one
// event that is new.
// Source of truth: docs/spec/statistics.md#new, and the two epochs that the test commits with the writer of collect.
#[tokio::test]
async fn richer_unsure_copy_is_not_new() {
    let rig = Rig::new().await;
    let mut ev = synthetic(20);
    ev.retain(|e| e.kind.0 == 1);
    // The writer copies the relay of an epoch from the registry.
    let relay = canonical(A).unwrap();
    let relay = rig.db.store().relay_id(&relay, "operator").await.unwrap();
    assert_eq!(relay, RelayId(1));
    let mut writer = rig.db.writer().await;
    let days = [
        (D, vec![(&ev[0], Level::Lean, Seen::New)]),
        (
            D + 1,
            vec![
                (&ev[0], Level::Full, Seen::Unsure),
                (&ev[1], Level::Full, Seen::New),
            ],
        ),
    ];
    for (number, (day, copies)) in (1..).zip(days) {
        let noon = i64::from(day) * 86_400_000 + 43_200_000;
        let mut epoch = testkit::epoch(number);
        for (e, level, seen) in copies {
            epoch.push(live(e, noon - 1_000, level), seen);
        }
        testkit::seal(&mut epoch, noon, noon);
        writer.commit(&epoch).await.unwrap();
        rig.ch("OPTIMIZE TABLE events FINAL").await;
        rig.pg("UPDATE collect_stop SET clean = true").await;
        rig.run(day).await;
    }
    let stored = "SELECT level, ins FROM events FINAL ORDER BY ins";
    assert_eq!(
        rig.read(stored).await,
        [format!("full {D}"), format!("full {}", D + 1)]
    );
    for counts in [
        "sum(n) FROM kind_day FINAL",
        "sum(events) FROM facet_month FINAL WHERE facet = 'level'",
        "sum(posts + replies) FROM author_counts FINAL",
    ] {
        let counts = format!("SELECT ins, {counts} GROUP BY ins ORDER BY ins");
        assert_eq!(
            rig.read(&counts).await,
            [format!("{D} 1"), format!("{} 1", D + 1)],
            "{counts}"
        );
    }
    assert_eq!(rig.read("SELECT sum(n) FROM author_kind").await, ["2"]);
}
