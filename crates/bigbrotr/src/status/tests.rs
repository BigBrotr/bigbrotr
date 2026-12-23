#![allow(clippy::unwrap_used, clippy::panic, clippy::as_conversions)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_store::pg::rows::alert_state::{self, Alert};
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Guard, Live};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::relay_status::{self, Class, Socket, Tick};
use bigbrotr_store::pg::rows::role_status;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::*;
use crate::cli::Style;
use crate::config;
use crate::date::Date;

/// A fixed reading time, so no case reads the clock.
pub(crate) const NOW: i64 = 1_810_112_043_000;

/// The limits of the shipped example file, with a two-line seed list.
pub(crate) fn derived() -> Derived {
    let seeds = config::seeds::parse(
        "# date: 2027-01-20\n# network_rate: 3000000\n# relays_per_event: 9.69\n\
         wss://relay.damus.io  # 0.178 1\nwss://nos.lol  # 0.3 1.2\n",
    )
    .unwrap();
    let path = format!("{}/../../config/example.toml", env!("CARGO_MANIFEST_DIR"));
    let checked = config::check(
        std::path::Path::new(&path),
        Date::parse_day("2027-01-21").unwrap(),
        Some(Ok(seeds)),
    );
    checked.valid.unwrap().1
}

pub(crate) fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// A part of collect at `at_ms` in the shape of `stages::Collect`, written as JSON as collect writes it.
pub(crate) fn part(at_ms: i64) -> Value {
    json!({
        "at_ms": at_ms, "since_ms": at_ms - 3_600_000,
        "no_other": { "since_ms": at_ms - 3_600_000, "enough": true },
        "relays": { "live": 1642, "beyond_live_budget": 0, "connecting": 3, "backoff": 155, "paused": 9,
                    "refusing": 3, "history": 1812, "history_done": 1211 },
        "ingest": { "events_per_s": 34.7, "copies_per_s": 336.0, "dedupe_hit_ratio": 0.996,
                    "repeated_bodies_ratio": 0.0002 },
        "lag": { "admit_s": 0.03, "derived_s": 0.9, "live_p95_s": 1.9 },
        "memory": { "used_bytes": 2_100_000_000u64, "limit_bytes": 2_478_704_579u64 },
        "history": { "since": "all", "open_from": "2026-11", "open_to": "2027-05" },
        "stages": {
            "sockets": { "live": 1744, "live_bytes_per_s": 10.2e6, "read_pause_s": 0.0, "out_of_live": 0,
                         "history_requests": 214, "history_bytes_per_s": 2.0e6, "history_bytes_60s": 120_000_000u64 },
            "hosts": { "paused": 3, "refusing_24h": 11, "hosts": 1240, "holding": 0 },
            "permits": { "live_bytes": 4_100_000u64, "history_bytes": 100_000_000u64 },
            "admission": { "queue_bytes": 300_000u64, "oldest_ms": 8, "copies_per_s": 27970.0, "new_ratio": 0.021,
                           "verify_busy_ratio": 0.2 },
            "dedupe": { "fallback": 1204, "oldest_ms": 41 },
            "writer": { "hot_months": 3, "oldest_ms": 1200, "cold_bytes": 41_000_000u64 },
            "wanted": { "oldest_ms": 360_000u64, "fetch_per_s": 8000.0 },
            "derived": { "tables": ["id_index", "tags"], "oldest_ms": 1400 }
        }
    })
}

/// The governor row at `row_ms` with `collect` as its part (none for `None`).
pub(crate) fn governor(row_ms: i64, collect: Option<Value>) -> Governor {
    let mut stages = json!({
        "transfer": { "month": "2027-01" },
        "store": { "record_bytes": 412_004_118_000u64, "volume_bytes": 3_600_000_000_000u64,
                   "disk_free_min_bytes": 10_000_000_000u64 }
    });
    if let Some(c) = collect {
        stages["collect"] = c;
    }
    Governor {
        at: at(row_ms),
        credit: 640_000_000,
        cap: 640_000_000,
        epoch_ms: 2000,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(87.0),
        m: Some(0.31),
        l: Some(0.16),
        delayed: 0,
        rejected: 0,
        disk_free: 3_190_000_000_000,
        wanted: 12_408,
        reason: "calm: credit up".to_owned(),
        stages,
    }
}

pub(crate) fn rows(g: Governor) -> Rows {
    Rows {
        governor: Some(g),
        epochs: Vec::new(),
        marked_days: 0,
        postgres_schema: Some(5),
        roles: Vec::new(),
        alerts: Vec::new(),
    }
}

const PIPE: Style = Style {
    tty: false,
    color: false,
    quiet: false,
};
const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
};

// Property: the state and the heartbeat of collect come from `at_ms` of its part, never from the time of the row,
// which a job's tick renews: older than 30 s is `stale`; a row with no part gives no `roles.collect`; a row that a
// crashed or foreign writer left (a part that does not parse, or values that no collect gives) is refused with its
// cause, never printed; a part from a clock ahead is `running` with age 0. The rows go through PostgreSQL and
// `Coordination`. Source of truth: docs/spec/flow.md#status ("at_ms older than 3 ticks (30 s) is stale") and
// docs/spec/api.md#res-status.
#[tokio::test]
async fn stale_collect() {
    let db = TempDb::new().await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let d = derived();
    let read_at = |g: Governor| {
        let (db, d) = (&db, &d);
        async move {
            row::upsert(db.postgres(), &g).await.unwrap();
            let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
            build(&read(&mut c).await.unwrap(), d, NOW)
        }
    };
    assert_eq!(
        build(&read(&mut c).await.unwrap(), &d, NOW),
        Err(Unread::NoRow)
    );

    let v = read_at(governor(NOW - 31_000, Some(part(NOW - 31_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!(role.state, RoleState::Stale);
    assert_eq!(v.doc.verdict.reason.as_deref(), Some("RoleDown"));

    let v = read_at(governor(NOW - 1_000, Some(part(NOW - 31_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!((role.state, role.heartbeat_age_s), (RoleState::Stale, 31));

    let v = read_at(governor(NOW - 1_000, Some(part(NOW - 30_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!((role.state, role.heartbeat_age_s), (RoleState::Running, 30));

    let v = read_at(governor(NOW, Some(part(NOW + 5_000))))
        .await
        .unwrap();
    let role = v.doc.roles.collect.unwrap();
    assert_eq!((role.state, role.heartbeat_age_s), (RoleState::Running, 0));

    // A first row from a job's tick, before any collect: no part. A new database, since a part once written stays.
    let fresh = TempDb::new().await;
    row::upsert(fresh.postgres(), &governor(NOW - 1_000, None))
        .await
        .unwrap();
    let mut c2 = Coordination::connect(&fresh.postgres_url()).await.unwrap();
    let v = build(&read(&mut c2).await.unwrap(), &d, NOW).unwrap();
    assert_eq!(v.doc.roles.collect, None);
    assert_eq!(v.doc.verdict.state, VerdictState::Ok);
    assert!(text::status(&v, Variant::Lines, &PIPE).contains("no state"));

    let mut done_above = part(NOW);
    done_above["relays"]["history_done"] = json!(1813);
    let mut no_relays = part(NOW);
    no_relays.as_object_mut().unwrap().remove("relays");
    let mut negative = part(NOW);
    negative["ingest"]["events_per_s"] = json!(-1.0);
    let mut share = part(NOW);
    share["ingest"]["dedupe_hit_ratio"] = json!(1.5);
    let mut backwards = part(NOW);
    backwards["since_ms"] = json!(NOW + 1);
    let mut unknown = part(NOW);
    unknown["extra"] = json!(1);
    for (name, bad) in [
        ("history_done above history", done_above),
        ("no relays", no_relays),
        ("a negative rate", negative),
        ("a share above 1", share),
        ("since after at", backwards),
        ("an unknown key", unknown),
        ("a string", json!("garbage")),
        ("null", Value::Null),
    ] {
        let got = read_at(governor(NOW, Some(bad))).await;
        assert!(matches!(got, Err(Unread::Collect(_))), "{name}: {got:?}");
    }
}

// Property: `status` prints and judges `wanted` against the bound of the governor row, which collect takes from its
// PostgreSQL share: one row above it is the bottleneck and holds the NIP-77 sessions, never the credit; at the bound it
// is neither. A row of a build that wrote no bound: 5,000,000. Source of truth: docs/spec/flow.md#status ("The
// bottleneck", step 2) and #neg; the bound of a `memory` of 9 GB in the table of #wanted-share.
#[test]
fn wanted_against_the_bound_of_the_row() {
    let d = derived();
    let at = |bound: Option<u64>, wanted: i64| {
        let mut g = governor(NOW, Some(part(NOW)));
        g.wanted = wanted;
        if let Some(rows) = bound {
            g.stages["store"]["wanted_max"] = json!(rows);
        }
        let v = build(&rows(g), &d, NOW).unwrap();
        let of = |variant| text::status(&v, variant, &PIPE);
        let (stages, credit) = (of(Variant::Stages), of(Variant::Credit));
        (v.doc.roles.collect.unwrap().bottleneck, stages, credit)
    };
    for (bound, max) in [(Some(1_142_086), 1_142_086), (None, 5_000_000)] {
        let (bottleneck, stages, credit) = at(bound, max + 1);
        assert_eq!(bottleneck, "wanted");
        assert!(stages.contains(&format!("of {max}")), "{stages}");
        let line = format!(
            "wanted\t{} (no new NIP-77 session above {max})\twarning:",
            max + 1
        );
        assert!(credit.contains(&line), "{credit}");
        assert!(
            credit.contains("wanted holds the NIP-77 sessions"),
            "{credit}"
        );
        assert!(credit.contains("no input holds the credit"), "{credit}");

        let (bottleneck, _, credit) = at(bound, max);
        assert_eq!(bottleneck, "sockets");
        assert!(
            !credit.contains("wanted holds the NIP-77 sessions"),
            "{credit}"
        );
    }
}

// Property: `--why credit` marks exactly the inputs past their threshold and names them in its last line; with the
// cold total at its quota it names the cold quota. Source of truth: docs/spec/cli.md#status (the example: parts 412
// and merges 0.94 marked, chain, wanted and disk not) and docs/spec/flow.md#cold-quota.
#[test]
fn why_credit_names_the_input() {
    let d = derived();
    let mut g = governor(NOW, Some(part(NOW)));
    (g.p, g.m, g.credit) = (Some(412.0), Some(0.94), 0);
    let v = build(&rows(g), &d, NOW).unwrap();
    let out = text::status(&v, Variant::Credit, &PIPE);
    let marked: Vec<&str> = out
        .lines()
        .filter(|l| l.ends_with("\twarning:"))
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    assert_eq!(marked, ["parts max", "merges"], "{out}");
    let checked = out.lines().filter(|l| l.ends_with("\tok")).count();
    assert_eq!(checked, 5, "{out}");
    assert!(out.contains("parts max, merges hold the credit"), "{out}");
    assert!(!out.contains("cold quota"), "{out}");

    let mut cold = part(NOW);
    cold["stages"]["writer"]["cold_bytes"] = json!(d.collect.cold_total);
    let v = build(&rows(governor(NOW, Some(cold))), &d, NOW).unwrap();
    let out = text::status(&v, Variant::Credit, &PIPE);
    let marked: Vec<&str> = out
        .lines()
        .filter(|l| l.ends_with("\twarning:"))
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    assert_eq!(marked, ["cold total"], "{out}");
    assert!(out.contains("the total cold quota holds history"), "{out}");
    assert_eq!(v.doc.roles.collect.unwrap().bottleneck, "writer");

    let calm = build(&rows(governor(NOW, Some(part(NOW)))), &d, NOW).unwrap();
    let out = text::status(&calm, Variant::Credit, &TTY);
    assert!(out.contains("no input holds the credit"), "{out}");
}

// Property: history work is left by `history_done` below `history` or by `wanted` alone, judged on the document's own
// fields; with work left the answer is a name of the STAGE column, without it `none`. Source of truth:
// docs/spec/flow.md#status ("History work is left when ...").
#[test]
fn work_left_from_the_document() {
    let d = derived();
    let mut all_done = part(NOW);
    all_done["relays"]["history_done"] = json!(1812);
    let mut g = governor(NOW, Some(all_done.clone()));
    let by_wanted = build(&rows(g.clone()), &d, NOW).unwrap();
    assert_eq!(by_wanted.doc.roles.collect.unwrap().bottleneck, "sockets");
    g.wanted = 0;
    let none = build(&rows(g), &d, NOW).unwrap();
    assert_eq!(none.doc.roles.collect.unwrap().bottleneck, "none");
    let left = build(&rows(governor(NOW, Some(part(NOW)))), &d, NOW).unwrap();
    assert_eq!(left.doc.roles.collect.unwrap().bottleneck, "sockets");
}

// Property: with collect stopped, the credit 0 that the tick of a job writes into the row is not read as collect's: a
// stale part of collect with no stage at its limit gives `none` with no history work left and `sockets` with work left,
// and the last line of `--stages` says so; the same row with a fresh part and credit 0 gives `permits`. A part exactly
// 30 s old is fresh, 1 ms more is stale. Source of truth: docs/spec/flow.md#status, "The bottleneck", step 2 ("while
// the `collect` part is fresh") and step 4, and #governor (the tick of a job: credit 0 and cap 0); the rows written here.
#[test]
fn bottleneck_reads_collects_credit_only() {
    let d = derived();
    for (age_ms, work_left, want) in [
        (31_000, false, "none"),
        (30_001, false, "none"),
        (31_000, true, "sockets"),
        (30_000, false, "permits"),
        (1_000, false, "permits"),
    ] {
        let mut p = part(NOW - age_ms);
        if !work_left {
            p["relays"]["history_done"] = p["relays"]["history"].clone();
        }
        let mut job = governor(NOW, Some(p));
        (job.credit, job.cap, job.wanted, job.l) = (0, 0, 0, Some(0.0));
        let v = build(&rows(job), &d, NOW).unwrap();
        let stages = text::status(&v, Variant::Stages, &PIPE);
        assert!(
            stages.ends_with(&format!("bottleneck now: {want}.\n")),
            "{age_ms} ms, work left {work_left}: {stages}"
        );
        assert_eq!(v.doc.roles.collect.unwrap().bottleneck, want);
    }
}

/// The relay of the hostile case: a URL with a path, an error text with an escape sequence and a bidirectional
/// override, and a reject reason key with a control character.
pub(crate) async fn hostile_relay(db: &TempDb) -> RelayUrl {
    let url = canonical("wss://Relay.Example.org/a%20b?x=1").unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap().0;
    let tick = Tick {
        socket: Socket::Backoff,
        class: Some(Class::Paged),
        attempts: 3,
        last_error: Some("closed \u{1b}[31mred\u{202e}txt".to_owned()),
        live_rate: Some(412.0),
        cold_bytes: Some(6_200_000),
        invalid: Some(json!({"bad\u{7}sig": 2})),
        seen_on_no_other: Some(0.004),
        ..Tick::new(i32::try_from(id).unwrap())
    };
    relay_status::upsert_changed(db.postgres(), at(NOW - 5_000), &[tick])
        .await
        .unwrap();
    url
}

// Property: each variant's text rendered from a saved view (written as JSON and read back) equals the text of the
// command's path on the same database read later; the text of a running and of a stale collect alike. Text from a
// relay prints with its control and bidirectional characters as escapes. Source of truth: docs/spec/cli.md#rules
// (the text is a rendering of the document and nothing more) and docs/spec/security.md#output.
#[tokio::test]
async fn renders_from_document() {
    let db = TempDb::new().await;
    let d = derived();
    let url = db.postgres_url();
    let relay_url = hostile_relay(&db).await;
    for at_ms in [NOW - 2_000, NOW - 120_000] {
        let mut g = governor(NOW - 1_000, Some(part(at_ms)));
        g.p = Some(412.0);
        row::upsert(db.postgres(), &g).await.unwrap();
        let first = view(&url, &d, NOW).await.ok().unwrap();
        let saved: View = serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap();
        let later = view(&url, &d, NOW + 9_000).await.ok().unwrap();
        for variant in [
            Variant::Lines,
            Variant::Stages,
            Variant::Credit,
            Variant::Disk,
        ] {
            for style in [PIPE, TTY] {
                let a = text::status(&saved, variant, &style);
                assert_eq!(a, text::status(&later, variant, &style), "{variant:?}");
                assert!(!a.is_empty());
            }
        }
        let lines = text::status(&saved, Variant::Lines, &TTY);
        assert!(lines.contains("1,642 relays live"), "{lines}");
        let stages = text::status(&saved, Variant::Stages, &TTY);
        assert!(stages.contains("bottleneck now: engine."), "{stages}");
    }
    let doc = relay(&url, &relay_url, d.collect.cold_per_relay)
        .await
        .ok()
        .unwrap();
    let saved: RelayDoc = serde_json::from_str(&serde_json::to_string(&doc).unwrap()).unwrap();
    for style in [PIPE, TTY] {
        let out = text::relay(&saved, &style);
        assert_eq!(out, text::relay(&doc, &style));
        assert!(
            !out.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "{out:?}"
        );
        assert!(!out.contains('\u{202e}'), "{out:?}");
        assert!(out.contains("\\u{001b}[31mred\\u{202e}txt"), "{out}");
        assert!(out.contains("bad\\u{0007}sig 2"), "{out}");
    }
    assert!(matches!(
        relay(&url, &canonical("wss://no.such.example.org").unwrap(), 1).await,
        Err(Failed::NoRelay(_))
    ));
    let added = canonical("wss://added.example.org").unwrap();
    db.store().relay_id(&added, "operator").await.unwrap();
    assert!(matches!(
        relay(&url, &added, 1).await,
        Err(Failed::NoRelayRow(u)) if u == added.as_str()
    ));
}

// Property: a read while collect commits tick after tick sees one tick whole: every number of the view comes from the
// same commit, the governor row, the newest epoch, the chain times of the newest 30 epochs and the marked days alike.
// Source of truth: the version written into each row of one transaction here, and the nearest-rank p95 of the chain
// times `start..=v` of the epochs that a reader of version `v` sees, worked out by hand (docs/spec/flow.md#status).
#[tokio::test]
async fn one_tick_per_read() {
    let db = TempDb::new().await;
    let d = derived();
    let url = db.postgres_url();
    let write = |v: i64| {
        let mut p = part(NOW + v);
        p["relays"]["live"] = json!(v);
        p["memory"]["used_bytes"] = json!(v);
        let mut g = governor(NOW + v, Some(p));
        (g.credit, g.wanted) = (v, v);
        g
    };
    row::upsert(db.postgres(), &write(0)).await.unwrap();
    let pg = db.postgres();
    // Tick `v`: the governor row, epoch `v` with a chain time of `v` ms, and insert day `v` marked, in one commit.
    let writes = async {
        for v in 1..=300 {
            pg.batch_execute("BEGIN").await.unwrap();
            row::upsert(pg, &write(v)).await.unwrap();
            let chain = i32::try_from(v).unwrap();
            pg.execute(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ($1, 'collect', now(), 0, 1, $2)",
                &[&v, &chain],
            )
            .await
            .unwrap();
            marked_day::mark(pg, Locator::IdIndex, chain, at(NOW))
                .await
                .unwrap();
            pg.batch_execute("COMMIT").await.unwrap();
        }
    };
    let reads = async {
        let mut seen = Vec::new();
        for _ in 0..100 {
            let v = view(&url, &d, NOW).await.ok().unwrap();
            let role = v.doc.roles.collect.unwrap();
            let version = i64::from(role.relays.live);
            assert_eq!(v.governor.credit, unsigned(version));
            assert_eq!(v.governor.wanted, unsigned(version));
            assert_eq!(v.doc.memory.collect.used_bytes, Some(unsigned(version)));
            assert_eq!(v.collect.unwrap().at_ms, NOW + version);
            assert_eq!(v.marked_days, unsigned(version));
            if version == 0 {
                assert_eq!((v.epoch, v.doc.lag.chain_s), (None, None));
            } else {
                let n = version.min(30);
                let start = version - n + 1;
                let rank = (n * 95 + 99) / 100;
                let p95 = (start + rank - 1) as f64 / 1000.0;
                assert_eq!(v.epoch, Some(version));
                assert_eq!(v.doc.lag.chain_s, Some(p95), "{version}");
            }
            seen.push(version);
        }
        seen
    };
    let ((), seen) = tokio::join!(writes, reads);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
}

#[test]
fn limits_and_chain() {
    let d = derived();
    let mut r = rows(governor(NOW, Some(part(NOW))));
    r.epochs = (1..=20)
        .map(|i| Batch {
            epoch: i,
            w: at(NOW),
            ins: 0,
            rows: 1,
            chain_ms: i32::try_from(i * 100).unwrap(),
        })
        .collect();
    let v = build(&r, &d, NOW).unwrap();
    // Nearest rank: the 19th of 20 sorted values.
    assert!((v.doc.lag.chain_s.unwrap() - 1.9).abs() < 1e-9);
    assert_eq!(chain_p95(&[]), None);
    assert_eq!(v.doc.disk.used_bytes, 412_004_118_000);
    assert_eq!(v.limits.cold_quota, d.collect.cold_total);
}

/// `g` as a governor with `disk_free_min = "auto"` writes it on the record of the first column of the table of
/// docs/spec/flow.md#disk: the largest partition 150 GB, so 180 GB.
pub(crate) fn auto_180(mut g: Governor) -> Governor {
    g.stages["store"]["disk_free_min_bytes"] = json!(180_000_000_000u64);
    g.stages["store"]["largest_partition"] =
        json!({ "table": "events", "partition": "202705", "bytes": 150_000_000_000u64 });
    g
}

// Property: with `"auto"` in the file (the shipped example file) and a largest record partition of 150 GB, `status`
// shows the thresholds of the governor in the document, in `--why disk` and in `--why credit`, never the 10 GB floor
// of the file. The row counts whoever wrote it and however old it is: a fresh row, the row of a collect stopped a day
// ago, and the row of a prune between two ticks of collect, with no `largest_partition` and no part of collect. The
// rows go through PostgreSQL. Source of truth: the table of docs/spec/flow.md#disk, read from the file, and
// docs/spec/flow.md#status (the thresholds come from the row, also from a stale one).
#[tokio::test]
async fn thresholds_of_the_governor_row() {
    let db = TempDb::new().await;
    let d = derived();
    let [refuse, collection, history, alert] =
        config::tests::disk_column(1).map(|gb| (gb * 1e9) as u64);
    let day = 86_400_000;
    let mut prune = auto_180(governor(NOW - 1_000, None));
    prune.stages["store"]
        .as_object_mut()
        .unwrap()
        .remove("largest_partition");
    for (name, g) in [
        ("fresh", auto_180(governor(NOW, Some(part(NOW))))),
        (
            "stale",
            auto_180(governor(NOW - day, Some(part(NOW - day)))),
        ),
        ("prune", prune),
    ] {
        row::upsert(db.postgres(), &g).await.unwrap();
        let v = view(&db.postgres_url(), &d, NOW).await.ok().unwrap();
        let disk = v.doc.disk;
        assert_eq!(
            (
                disk.refuse_bytes,
                disk.collection_stop_bytes,
                disk.history_stop_bytes
            ),
            (refuse, collection, history),
            "{name}"
        );
        let why = text::status(&v, Variant::Disk, &PIPE);
        for (label, at) in [
            ("alert", alert),
            ("history", history),
            ("collection", collection),
            ("refuse", refuse),
        ] {
            assert!(why.contains(&format!("{label}\t{at}\t")), "{name}: {why}");
        }
        let credit = text::status(&v, Variant::Credit, &PIPE);
        assert!(
            credit.contains("(history stops below 300.00 GB)"),
            "{name}: {credit}"
        );
    }
}

// Property: the chain row names the last acknowledged epoch of collect by the time of its seal, as a time of day in
// UTC, also while an import wrote a later epoch; with no `batch` row of collect it says "no epoch". Source of truth:
// the sample of docs/spec/flow.md#status (`epoch 10:42:08Z`), and the rows written here: 2026-12-09 10:42:08.212 UTC is
// 1,796,812,928,212 ms.
#[tokio::test]
async fn chain_row_shows_the_seal_time() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    row::upsert(pg, &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let chain = async || {
        let v = view(&db.postgres_url(), &derived(), NOW)
            .await
            .ok()
            .unwrap();
        let out = text::status(&v, Variant::Stages, &PIPE);
        out.lines()
            .find(|l| l.starts_with("chain"))
            .unwrap_or_else(|| panic!("no chain row: {out}"))
            .to_owned()
    };
    let insert = async |epoch: &str, writer: &str| {
        pg.execute(
            &format!(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
                 VALUES ((extract(epoch FROM timestamptz '{epoch}') * 1000)::bigint, '{writer}', now(), 0, 1, 310)"
            ),
            &[],
        )
        .await
        .unwrap();
    };
    insert("2026-12-09 10:43:00+00", "import:1").await;
    assert!(chain().await.contains("no epoch"));
    insert("2026-12-09 10:42:06.199+00", "collect").await;
    insert("2026-12-09 10:42:08.212+00", "collect").await;
    let row = chain().await;
    assert!(row.contains("epoch 10:42:08Z"), "{row}");
}

// Property: a value that the rows do not give is `null` in the document and `—` in each line of the default text
// that prints it, and "not read" in `--why credit`, never 0: `p` and `m` NULL (the governor could not read the engine),
// `l` NULL, a cap of 0, no `batch` row. The same values read give numbers. Source of truth: docs/spec/api.md#res-status
// ("Not read is null") and the finding on #1547 (the `governor` and `lag` lines printed 0).
#[test]
fn not_read_lines() {
    let d = derived();
    let mut g = governor(NOW, Some(part(NOW)));
    (g.p, g.m, g.l, g.cap) = (None, None, None, 0);
    let v = build(&rows(g), &d, NOW).unwrap();
    let doc = &v.doc.roles.collect.as_ref().unwrap().governor;
    assert_eq!(
        (doc.credit_ratio, doc.parts_max, doc.merge_pool_ratio),
        (None, None, None)
    );
    assert_eq!(v.doc.lag.chain_s, None);
    for style in [PIPE, TTY] {
        let out = text::status(&v, Variant::Lines, &style);
        let line = |label: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(label))
                .unwrap_or_else(|| panic!("{label}: {out}"))
                .to_owned()
        };
        assert!(
            line("governor").contains("credit — · parts max — · merges — · wanted"),
            "{out}"
        );
        assert!(
            line("lag").contains("live p95 1.9 s · chain — of the 2 s epoch (—)"),
            "{out}"
        );
        assert!(
            line("memory").contains("clickhouse — / ") && line("memory").contains("postgres — / "),
            "{out}"
        );
        let stages = text::status(&v, Variant::Stages, &style);
        assert!(!stages.contains("0.00 s"), "{stages}");
        let credit = text::status(&v, Variant::Credit, &style);
        for input in ["credit not read", "parts max", "merges", "chain"] {
            let l = credit.lines().find(|l| l.contains(input)).unwrap();
            assert!(l.contains("not read"), "{input}: {credit}");
        }
    }

    let mut r = rows(governor(NOW, Some(part(NOW))));
    r.epochs = vec![Batch {
        epoch: 1,
        w: at(NOW),
        ins: 0,
        rows: 1,
        chain_ms: 310,
    }];
    let out = text::status(&build(&r, &d, NOW).unwrap(), Variant::Lines, &PIPE);
    assert!(
        out.contains("credit 100 % · parts max 87 · merges 0.31 · wanted 12408"),
        "{out}"
    );
    assert!(
        out.contains("live p95 1.9 s · chain 0.31 s of the 2 s epoch (16 %)"),
        "{out}"
    );
}

// Property: a `governor` row whose `store` part lacks `record_bytes`, `volume_bytes` or `disk_free_min_bytes` is refused,
// never read as 0 bytes nor as the value of the file; the governor writes the three with each row. A value that is no
// whole number of bytes is no value. A `disk_free_min_bytes` of 0 is one (a file with "0GB", or a prune on an engine
// with no refusal and no row before it): no free space is below a guard; the largest value overflows no threshold.
// Source of truth: docs/spec/api.md#res-status and crates/store/src/governor.rs (the row it writes).
#[test]
fn store_part_without_sizes() {
    let d = derived();
    for key in ["record_bytes", "volume_bytes", "disk_free_min_bytes"] {
        let mut g = governor(NOW, Some(part(NOW)));
        g.stages["store"].as_object_mut().unwrap().remove(key);
        assert_eq!(build(&rows(g), &d, NOW), Err(Unread::Store(key)));
        for odd in [
            json!("180000000000"),
            json!(-1),
            json!(1.5),
            json!(1e30),
            Value::Null,
            json!({}),
        ] {
            let mut g = governor(NOW, Some(part(NOW)));
            g.stages["store"][key] = odd.clone();
            assert_eq!(
                build(&rows(g), &d, NOW),
                Err(Unread::Store(key)),
                "{key} {odd}"
            );
        }
    }
    for (value, refuse, history) in [(0, 0, 0), (u64::MAX, u64::MAX, u64::MAX)] {
        let mut g = governor(NOW, Some(part(NOW)));
        g.stages["store"]["disk_free_min_bytes"] = json!(value);
        let v = build(&rows(g), &d, NOW).unwrap();
        let disk = v.doc.disk;
        assert_eq!(
            (disk.refuse_bytes, disk.history_stop_bytes),
            (refuse, history)
        );
        let why = text::status(&v, Variant::Disk, &PIPE);
        let past = why.lines().filter(|l| l.ends_with("\twarning:")).count();
        assert_eq!(past, if value == 0 { 0 } else { 4 }, "{why}");
    }
    let mut g = governor(NOW, None);
    g.stages.as_object_mut().unwrap().remove("store");
    assert_eq!(build(&rows(g), &d, NOW), Err(Unread::Store("record_bytes")));
}

/// The `alert_state` row `alert`: started at `since`, ended at `resolved`, its last request at `sent` with its error.
fn alert(
    alert: &str,
    since: Option<i64>,
    resolved: Option<i64>,
    sent: Option<(i64, Option<&str>)>,
) -> Alert {
    Alert {
        alert: alert.to_owned(),
        severity: alert_state::Severity::Warn,
        state: if since.is_some() && resolved.is_none() {
            alert_state::State::Firing
        } else {
            alert_state::State::Resolved
        },
        since: since.map(at),
        value: None,
        resolved_at: resolved.map(at),
        notified_at: sent.map(|(t, _)| at(t)),
        notify_error: sent.and_then(|(_, e)| e.map(str::to_owned)),
        reading: None,
    }
}

/// The `role_status` row of maintain with `setup` as its gaps.
fn maintain(setup: Option<Value>) -> RoleStatus {
    let mut fields = serde_json::Map::new();
    if let Some(gaps) = setup {
        fields.insert(SETUP.to_owned(), gaps);
    }
    RoleStatus {
        role: Role::Maintain,
        at: at(NOW),
        state: role_status::State::Running,
        since: at(NOW - 60_000),
        fields,
    }
}

/// The `notify` line of the default text of `status` in a pipe; `None`: no such line.
fn notify_line(v: &View) -> Option<String> {
    text::status(v, Variant::Lines, &PIPE)
        .lines()
        .find_map(|l| l.strip_prefix("notify\t"))
        .map(str::to_owned)
}

// status::alert_targets. Property: `setup`, `notify` and `heartbeat` come from the row of maintain and the rows of
// `alert_state`, written and read through PostgreSQL: on is a target with no gap, with its last delivery; the time of a
// target that fails is that of the first change that no request delivered since the last answered one, so the line says
// since when; a failure before an answered request is over; a target that is off shows no old delivery; the heartbeat
// has its own row, whose error is no error of `notify_url`. With no maintain, or with a row that holds no such list (an
// older build, or hostile bytes), the three are `null` and the text has no line. An error with control characters
// prints inert. Source of truth: docs/spec/api.md#res-status (`setup`, `notify`, `heartbeat`; not read is `null`),
// docs/spec/cli.md#status (the notify line), docs/spec/flow.md#alerts ("notify failed since"), the rows written here.
#[tokio::test]
async fn alert_targets() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let d = derived();
    row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let gaps = |backup, notify, heartbeat| Some(json!(setup_gaps(backup, notify, heartbeat)));
    let read_back = async |fields: Option<Value>, rows: &[Alert]| {
        c.upsert_role_status(&maintain(fields)).await.unwrap();
        db.postgres()
            .batch_execute("DELETE FROM alert_state")
            .await
            .unwrap();
        c.put_alerts(rows).await.unwrap();
        view(&db.postgres_url(), &d, NOW).await.ok().unwrap()
    };
    let delivery = |on, last_sent_ms, last_error: Option<&str>| {
        Some(Delivery {
            on,
            last_sent_ms,
            last_error: last_error.map(str::to_owned),
        })
    };

    let v = view(&db.postgres_url(), &d, NOW).await.ok().unwrap();
    assert_eq!(
        (&v.doc.setup, &v.doc.notify, &v.doc.heartbeat),
        (&None, &None, &None)
    );
    assert_eq!(notify_line(&v), None, "no maintain ever ran");
    let none_on = read_back(gaps(false, false, false), &[]).await;
    let ids: Vec<SetupId> = none_on
        .doc
        .setup
        .as_ref()
        .unwrap()
        .iter()
        .map(|g| g.id)
        .collect();
    assert_eq!(ids, [SetupId::Backup, SetupId::Notify, SetupId::Heartbeat]);
    assert_eq!(
        notify_line(&none_on).as_deref(),
        Some("off · heartbeat off")
    );

    let sent = NOW - 600_000;
    let beat = alert(
        HEARTBEAT,
        None,
        None,
        Some((NOW - 10_000, Some("HTTP 500"))),
    );
    let failed = Some("HTTP 503");
    let first_failed = alert("DiskLow", Some(sent), None, Some((sent + 900_000, failed)));
    for (rows, want, line) in [
        (vec![], delivery(true, None, None), "on · nothing sent yet"),
        (
            vec![
                alert("BackupLate", Some(sent), None, Some((sent, None))),
                alert(
                    "DiskLow",
                    Some(sent - 1),
                    Some(sent),
                    Some((sent - 5, failed)),
                ),
                alert("ChainSlow", None, None, None),
            ],
            delivery(true, Some(sent), None),
            "on · last alert sent 2027-05-12 08:44 UTC ok",
        ),
        (
            vec![
                alert(
                    "BackupLate",
                    Some(sent - 60_000),
                    None,
                    Some((sent - 60_000, None)),
                ),
                alert(
                    "ChainSlow",
                    Some(sent - 9),
                    Some(sent + 5),
                    Some((sent + 5, failed)),
                ),
                first_failed.clone(),
            ],
            delivery(true, Some(sent), failed),
            "on · last alert failed since 2027-05-12 08:44 UTC error: HTTP 503",
        ),
    ] {
        let rows: Vec<Alert> = rows.into_iter().chain([beat.clone()]).collect();
        let v = read_back(gaps(true, true, false), &rows).await;
        assert_eq!(v.doc.notify, want);
        assert_eq!(v.doc.heartbeat, delivery(false, None, None));
        let line = format!("{line} · heartbeat off");
        assert_eq!(notify_line(&v).as_deref(), Some(line.as_str()));
        let v = read_back(gaps(true, false, true), &rows).await;
        assert_eq!(v.doc.notify, delivery(false, None, None));
        assert_eq!(
            v.doc.heartbeat,
            delivery(true, Some(NOW - 10_000), Some("HTTP 500"))
        );
        assert_eq!(
            notify_line(&v).as_deref(),
            Some(
                "off · heartbeat on · last heartbeat failed since 2027-05-12 08:53 UTC error: HTTP 500"
            )
        );
    }

    for fields in [
        None,
        Some(json!("all set")),
        Some(json!([{ "id": "\u{1b}[31m", "state": "off", "fix": [] }])),
        Some(json!(null)),
    ] {
        let v = read_back(fields.clone(), std::slice::from_ref(&first_failed)).await;
        assert_eq!(
            (&v.doc.setup, &v.doc.notify, &v.doc.heartbeat),
            (&None, &None, &None),
            "{fields:?}"
        );
        assert_eq!(notify_line(&v), None, "{fields:?}");
    }
    let hostile = alert(
        "DiskLow",
        Some(sent),
        None,
        Some((sent, Some("a\u{1b}[31m\nb\u{202e}"))),
    );
    let v = read_back(gaps(true, true, true), &[hostile]).await;
    for style in [&PIPE, &TTY] {
        let text = text::status(&v, Variant::Lines, style);
        assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
    }
}

// status::maintain_down_printed. Property: a fresh part of collect that names maintain down gives the verdict line with
// the fix for maintain, alone with `-q` and as the first line of the default text, and nothing of the stored value,
// which a foreign writer of the row may have made; an old part says nothing of maintain: the reason is collect's own
// `RoleDown`; without the value no verdict line opens the default text. Source of truth: docs/spec/flow.md#alerts
// (collect evaluates `RoleDown` for maintain; its fix) and docs/spec/cli.md#status (the verdict line is the first).
#[test]
fn maintain_down_printed() {
    let quiet = Style {
        quiet: true,
        ..PIPE
    };
    let line = "verdict\tfail · RoleDown · fix: docker compose ps; docker compose logs maintain\n";
    let ok = build(&rows(governor(NOW, Some(part(NOW)))), &derived(), NOW).unwrap();
    assert!(text::status(&ok, Variant::Lines, &PIPE).starts_with("collect\t"));
    let mut p = part(NOW - 1_000);
    let down = "maintain status row 31 s old\u{1b}[31m wss://hostile.example";
    p["maintain"] = json!({ "down": down, "restarts": 0 });
    let view = build(&rows(governor(NOW, Some(p.clone()))), &derived(), NOW).unwrap();
    assert_eq!(text::status(&view, Variant::Lines, &quiet), line);
    let lines = text::status(&view, Variant::Lines, &PIPE);
    assert!(lines.starts_with(line), "{lines}");
    assert!(
        !lines.contains("hostile") && !lines.contains('\u{1b}'),
        "{lines}"
    );
    let old = build(&rows(governor(NOW, Some(p))), &derived(), NOW + 30_001).unwrap();
    assert_eq!(old.doc.verdict.fix, ["docker compose up -d collect"]);
}
