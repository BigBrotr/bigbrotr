//! The failure of a statistics table, from its run to the list that maintain reads (docs/spec/statistics.md#failed).

use bigbrotr_core::doc::FailedWhy;
use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::failed;
use bigbrotr_jobs::stats::monthly;
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::TempDb;

use crate::overlap::{self, MONTH, START, monthly_rows, table};
use crate::rebuild::trigger;
use crate::rig::{self, D, Ev, ONE, Rig, after};
use crate::run::limited;

const OCTOBER: u32 = 202_610;
const MEMORY: &str = "there was not enough memory for it";
const REFUSED: &str = "ClickHouse refused a statement (VIOLATED_CONSTRAINT, code 469)";

/// What a maintain that starts now reads on the day after `D`, one line for each table.
async fn standing(rig: &Rig) -> Vec<String> {
    let coordination = Coordination::connect(&rig.db.postgres_url()).await.unwrap();
    let standing = failed::standing(&coordination, after(D)).await.unwrap();
    let line = |f: &failed::Standing| {
        let t = &f.table;
        assert!(t.since_ms <= t.tried_ms && t.next_ms.is_none(), "{t:?}");
        let waits_for = t.waits_for.as_deref().unwrap_or("-");
        let months = t.months.join(",");
        format!(
            "{} {} {waits_for} [{months}] {}: {}",
            f.job, t.table, t.tries, t.reason
        )
    };
    standing.iter().map(line).collect()
}

async fn state(rig: &Rig, table: &str) -> String {
    let sql = format!("SELECT state FROM derived WHERE tbl = '{table}'");
    rig.db.postgres().query_one(&sql, &[]).await.unwrap().get(0)
}

// Property: a month that fails is in the list when its run ends, with its reason, and a second try keeps the time of the
// first; another month that works does not take it away, and the table stays failed; a table that waits for its month
// says so; two tables have two reasons; when the month is made nothing is in the list and the table is ok. Restricted: a
// table of the month end that is not due does not wait. The failed month has the last turn among those that wait, and a
// position that this version cannot read holds back nothing. Source of truth: docs/spec/statistics.md#failed; the limit and
// the constraint that no row meets, set here.
#[tokio::test]
async fn a_failed_month_is_said() {
    let rig = Rig::new().await;
    let events: Vec<Ev> = [
        (1, START + 5),
        (2, START + 6),
        (3, START - 5),
        (4, START - 6),
    ]
    .into_iter()
    .map(|(n, at)| {
        let ev = Ev::new(1, &rig::hex32(b'p', 1), at, &rig::hex32(b'e', n), D);
        let ev = ev.seen(1, "live", rig::T, D);
        if n % 2 == 1 {
            ev.seen(2, "live", rig::T, D)
        } else {
            ev
        }
    })
    .collect();
    rig.write(&events).await;
    rig.run(D).await;
    monthly_rows(&rig).await;
    assert_eq!(standing(&rig).await, [""; 0]);

    // A row of November takes 160 MB while it is written, and nothing else here comes near the limit.
    let wide = "length(range(toUInt64(20000000 + month % 1))) > 0";
    rig.ch(&format!(
        "ALTER TABLE overlap ADD CONSTRAINT wide CHECK month != {MONTH} OR {wide}"
    ))
    .await;
    let store = limited(&rig, "max_memory_usage = 100000000").await;
    let session = Session::open(rig.job()).await.unwrap();
    let fails = async || {
        let job = rig.job_on(&store);
        let ran = rig::month(job, &session, table("overlap"), MONTH, 1_000).await;
        let error = ran.unwrap_err();
        assert!(
            error.to_string().contains("MEMORY_LIMIT_EXCEEDED"),
            "{error:?}"
        );
    };
    fails().await;
    assert_eq!(
        standing(&rig).await,
        [format!("monthly overlap - [2026-11] 1: {MEMORY}")]
    );
    let since = "SELECT checkpoint->'202611'->>'since_ms' FROM job WHERE name = 'failed:overlap'";
    let since = async || -> String {
        let row = rig.db.postgres().query_one(since, &[]).await.unwrap();
        row.get(0)
    };
    let first = since().await;
    fails().await;
    assert_eq!(since().await, first);
    // the failed month is the last one of the months that wait, and the newest one that never ran is before it
    let months = async || -> Vec<u32> {
        let waiting = monthly::waiting(rig.job(), &session).await.unwrap();
        waiting.into_iter().map(|(month, _)| month).collect()
    };
    assert_eq!(months().await, [OCTOBER, MONTH]);
    rig.pg("UPDATE job SET checkpoint = replace(checkpoint::text, '202611', '202610')::jsonb WHERE name = 'failed:overlap'")
        .await;
    assert_eq!(months().await, [MONTH, OCTOBER]);
    rig.pg("UPDATE job SET checkpoint = replace(checkpoint::text, '202610', '202611')::jsonb WHERE name = 'failed:overlap'")
        .await;

    overlap::run(&rig, "overlap", OCTOBER, 1_000).await.unwrap();
    assert_eq!(state(&rig, "overlap").await, "failed");
    let waits = overlap::run(&rig, "replication_month", MONTH, 1_000).await;
    assert!(waits.is_err(), "{waits:?}");
    rig.ch("ALTER TABLE seen_only_here ADD CONSTRAINT none CHECK month = 0")
        .await;
    let refused = overlap::run(&rig, "seen_only_here", MONTH, 1_000).await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(
        standing(&rig).await,
        [
            format!("monthly overlap - [2026-11] 2: {MEMORY}"),
            format!("monthly seen_only_here - [2026-11] 1: {REFUSED}"),
            format!("monthly replication_month overlap [2026-11] 1: {MEMORY}"),
        ]
    );

    rig.ch("ALTER TABLE overlap DROP CONSTRAINT wide").await;
    rig.ch("ALTER TABLE seen_only_here DROP CONSTRAINT none")
        .await;
    for name in ["overlap", "seen_only_here", "replication_month"] {
        overlap::run(&rig, name, MONTH, 1_000).await.unwrap();
        assert_eq!(state(&rig, name).await, "ok", "{name}");
    }
    assert_eq!(standing(&rig).await, [""; 0]);

    // A position of another form is no failure and stops no run.
    rig.pg("UPDATE job SET checkpoint = '[1]' WHERE name = 'failed:overlap'")
        .await;
    assert_eq!(standing(&rig).await, [""; 0]);
    overlap::run(&rig, "overlap", MONTH, 1_000).await.unwrap();
    assert_eq!(state(&rig, "overlap").await, "ok");
}

// Property: a table of the insert days whose step fails is in the list with its reason, and each table that reads it
// waits for it; the tables that do not read it are made. The next pass makes them all, and the list is empty. Source of
// truth: docs/spec/statistics.md#failed and the `after` of its table of steps; the constraint that no row meets, set here.
#[tokio::test]
async fn a_failed_day_is_said() {
    let rig = Rig::new().await;
    let ev = Ev::new(1, &rig::hex32(b'p', 1), START + 5, &rig::hex32(b'e', 1), D);
    rig.write(&[ev.seen(1, "live", rig::T, D)]).await;
    rig.ch("ALTER TABLE author_day ADD CONSTRAINT none CHECK day = '1970-01-01'")
        .await;
    let report = rig.run_k(D, ONE).await;
    assert!(!report.failed.is_empty());
    let failed = standing(&rig).await;
    assert_eq!(
        failed[0],
        format!("statistics author_day - [] 1: {REFUSED}")
    );
    let waits = |line: &String| line.contains(" author_day [] 1: ") && line.ends_with(REFUSED);
    assert!(
        failed.len() > 1 && failed[1..].iter().all(waits),
        "{failed:?}"
    );
    assert!(
        failed.iter().any(|line| line.contains(" active_authors ")),
        "{failed:?}"
    );
    assert!(
        !failed.iter().any(|line| line.contains(" kind_day ")),
        "{failed:?}"
    );

    rig.ch("ALTER TABLE author_day DROP CONSTRAINT none").await;
    rig.run(D).await;
    assert_eq!(standing(&rig).await, [""; 0]);
}

// Property: a reason holds no byte of the row that the engine quotes in its error. Source of truth: the author of the
// row, written here.
#[tokio::test]
async fn a_reason_quotes_no_row() {
    let rig = Rig::new().await;
    let author = rig::hex32(b'p', 1);
    rig.write(&[Ev::new(1, &author, START + 5, &rig::hex32(b'e', 1), D)])
        .await;
    rig.ch("ALTER TABLE author_kind ADD CONSTRAINT none CHECK kind = 0")
        .await;
    let report = rig.run_k(D, ONE).await;
    assert!(!report.failed.is_empty());
    let coordination = Coordination::connect(&rig.db.postgres_url()).await.unwrap();
    let standing = failed::standing(&coordination, after(D)).await.unwrap();
    let of = |name: &str| standing.iter().find(|f| f.table.table == name).unwrap();
    assert_eq!(of("author_kind").table.why, FailedWhy::Other);
    assert_eq!(of("author_kind").table.reason, REFUSED);
}

// Property: the checks of the days of a pass that fail end it before a table has a day, so each table that waited for it
// has the failure, as when the read of the pass fails; the next pass makes them all. Source of truth:
// docs/spec/statistics.md#failed ("when one read for many tables fails"); the body with no sighting, whose check reads the
// table that is away here.
#[tokio::test]
async fn a_failed_check_is_said() {
    let rig = Rig::new().await;
    let ev = |n| Ev::new(1, &rig::hex32(b'p', 1), START + 5, &rig::hex32(b'e', n), D);
    rig.write(&[ev(1).seen(1, "live", rig::T, D), ev(2).unseen()])
        .await;
    rig.ch("RENAME TABLE prune_kept TO away").await;
    let run = Box::pin(day::run(rig.job(), after(D), ONE));
    let ran = rig.beside_collect(run).await;
    assert!(ran.is_err(), "{ran:?}");
    let failed = standing(&rig).await;
    let gone = "statistics kind_day - [] 1: a table of the record is missing in ClickHouse (UNKNOWN_TABLE, code 60)";
    assert!(failed.contains(&gone.to_owned()), "{failed:?}");

    rig.ch("RENAME TABLE away TO prune_kept").await;
    rig.run(D).await;
    assert_eq!(standing(&rig).await, [""; 0]);
}

// Property: a rebuild makes the tables of the first day of an installation, and the checks of that day are alone in their
// pass: when they fail, each table that waits for the next day has the failure, for it gets none before them. The pass
// that ends well takes it away. Source of truth: docs/spec/statistics.md#failed ("each table that waited for it").
#[tokio::test]
async fn a_failed_check_of_a_first_day_is_said() {
    let rig = Rig::over(TempDb::reading(rig::HEADLINES).await).await;
    let relay = rig::A;
    rig.ch(&format!(
        "INSERT INTO relays (id, url, network, host) VALUES (1, '{relay}', 'clearnet', 1)"
    ))
    .await;
    rig.pg("UPDATE collect_stop SET clean = true").await;
    let ev = |n, day| {
        Ev::new(
            1,
            &rig::hex32(b'p', 1),
            START + 5,
            &rig::hex32(b'e', n),
            day,
        )
    };
    rig.write(&[ev(1, D).seen(1, "live", rig::T, D), ev(2, D).unseen()])
        .await;
    rig.ch("RENAME TABLE prune_kept TO away").await;
    let made = trigger(&rig, D).await.unwrap();
    assert!(made.failed.is_empty(), "{:?}", made.failed);
    let fails = async |day| {
        let run = Box::pin(day::run(rig.job(), after(day), ONE));
        assert!(rig.beside_collect(run).await.is_err());
        standing(&rig).await
    };
    // no table waits for a day
    assert_eq!(fails(D).await, [""; 0]);
    rig.write(&[ev(3, D + 1).seen(1, "live", rig::T, D + 1)])
        .await;
    let failed = fails(D + 1).await;
    let gone = "statistics kind_day - [] 1: a table of the record is missing in ClickHouse (UNKNOWN_TABLE, code 60)";
    assert!(failed.contains(&gone.to_owned()), "{failed:?}");

    rig.ch("RENAME TABLE away TO prune_kept").await;
    rig.run(D + 1).await;
    assert_eq!(standing(&rig).await, [""; 0]);
}

// Property: a table that lags behind the others has its day first, so when the read of that pass fails, the others get no
// later day either and have the failure too. Source of truth: docs/spec/statistics.md#failed ("each table that waited for
// it").
#[tokio::test]
async fn a_failed_pass_of_one_table_is_said_of_all() {
    let rig = Rig::new().await;
    let ev = |n, day| {
        Ev::new(
            1,
            &rig::hex32(b'p', 1),
            START + 5,
            &rig::hex32(b'e', n),
            day,
        )
    };
    rig.ch("ALTER TABLE kind_day ADD CONSTRAINT none CHECK kind = 0")
        .await;
    for (n, day) in [(2, D), (3, D + 1)] {
        rig.write(&[ev(n, day).seen(1, "live", rig::T, day)]).await;
        assert!(!rig.run_k(day, ONE).await.failed.is_empty());
    }
    let lags = standing(&rig).await;
    assert!(lags[0].starts_with("statistics kind_day - "), "{lags:?}");
    let is_relay_day = |line: &String| line.starts_with("statistics relay_day - [] 1: ");
    assert!(!lags.iter().any(is_relay_day), "{lags:?}");

    rig.ch("ALTER TABLE kind_day DROP CONSTRAINT none").await;
    rig.write(&[ev(1, D + 2).seen(1, "live", rig::T, D + 2)])
        .await;
    rig.ch("RENAME TABLE events TO away").await;
    let run = Box::pin(day::run(rig.job(), after(D + 2), ONE));
    assert!(rig.beside_collect(run).await.is_err());
    let failed = standing(&rig).await;
    assert!(failed.iter().any(is_relay_day), "{failed:?}");

    rig.ch("RENAME TABLE away TO events").await;
    rig.run(D + 2).await;
    assert_eq!(standing(&rig).await, [""; 0]);
}
