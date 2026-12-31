//! What the surfaces say of an event that a relay leaves out of its lists (docs/spec/data.md#presence), from the audit of
//! collect to the page.

use std::process::Stdio;
use std::time::{Duration, SystemTime};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::time::Partition;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, Kind, KindPolicy, Level, Method, Received, SessionId, verify};
use bigbrotr_jobs::stats::rebuild::{self as statistics, Removed};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_replay::{Class, Config, Hostile, Nip77, Rate, fixtures};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit;
use serde_json::Value;

use super::common::history::days_of_last_month;
use super::common::role::{Collect as Role, RELAYS_AT, count, env, urls, wait_until};
use super::one_count::{Surfaces, words};
use super::{ops, page, record};

/// The first event of the seconds from `at` on that the hostile relay leaves out of its set (`hides`), or not: those
/// whose id starts with an even byte.
fn event(kind: u16, at: u64, targets: &[&Event], hides: bool) -> Event {
    let tags: Vec<Vec<String>> = (targets.iter())
        .map(|e| vec!["e".to_owned(), hex::encode(e.id.0)])
        .collect();
    let signed = |at| {
        fixtures::signed(
            &fixtures::keys()[0],
            at,
            Kind(kind),
            tags.clone(),
            String::new(),
        )
    };
    (at..)
        .map(signed)
        .find(|e| e.id.0[0].is_multiple_of(2) == hides)
        .unwrap()
}

// Property: a relay got a request to delete two events, deleted one and serves the other one by id alone: the audit of
// that month ends `ok`, and then the page of each event, its document and list of relays, and the deletion compliance of
// the month say that the relay still has the one, and that it removed the other one, by the cause `deleted`. Hostile:
// the relay leaves the deleted event out of its NIP-77 set. Source of truth: what the relay serves by id;
// docs/spec/data.md#presence and docs/spec/statistics.md#deletion-compliance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_event_that_a_relay_serves() {
    let db = record::database().await;
    let (day, date) = days_of_last_month(&db).await;
    let kept: Vec<Event> = (0..12)
        .map(|i| event(1, day + 60 * i, &[], false))
        .collect();
    let (served, deleted) = (
        event(1, day + 4_000, &[], true),
        event(1, day + 5_000, &[], true),
    );
    let request = event(5, day + 6_000, &[&served, &deleted], false);
    let net = bigbrotr_replay::Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus: kept.iter().chain([&served, &request]).cloned().collect(),
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::HideFromSet { broad_req: false }],
            classes: vec![Class::Nip77(Nip77::default())],
            served_log: None,
        },
    )
    .await
    .unwrap();
    let urls = urls(&net);
    let url = canonical(&urls[0]).unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();

    // The relay gave the events three hours ago and the request one hour ago. A walk covered both months, and since then
    // came a revisit and an audit of this month: that of the last month is due, and asks for the targets of the request.
    let now = record::now_ms();
    let events = kept.iter().chain([&served, &deleted]);
    let copies = events.map(|e| (e, 180)).chain([(&request, 62)]);
    let mut epoch = testkit::epoch(1);
    let pool = Pool::new(1 << 20, 0, 0);
    for (e, minutes) in copies {
        let copy = Received {
            relay,
            session: SessionId(1),
            method: Method::Req,
            access: bigbrotr_core::Access::Anon,
            raw: e.to_json().into(),
            recv_ms: now - minutes * 60_000,
            permit: pool.try_take(PoolKind::Live, 1).unwrap(),
        };
        let copy = verify::admit(&copy, &KindPolicy::all(Level::Full), 512 << 10, |_| None);
        epoch.push(copy.unwrap(), Seen::New);
    }
    testkit::seal(&mut epoch, now, now);
    db.writer().await.commit(&epoch).await.unwrap();
    let since = Partition::of(day).start();
    let session = |id: u32, method: &str, filter: &str, from: &str, minutes: u32| {
        let at = format!("now() - {}", minutes * 60);
        format!(
            "SELECT {id}, {}, '{method}', '{filter}', {from}, toUnixTimestamp({at}), {at}, {at}, 'ok', {}",
            relay.0,
            id - 1
        )
    };
    let this_month = "toUnixTimestamp(toDateTime(toStartOfMonth(now('UTC')), 'UTC'))";
    let rows = [
        session(1, "req", "{}", &since.to_string(), 120),
        session(
            2,
            "neg",
            r#"{"revisit":true}"#,
            "toUnixTimestamp(now()) - 172800",
            4,
        ),
        session(3, "neg", r#"{"revisit":true,"audit":true}"#, this_month, 4),
    ];
    let columns = "id, relay, method, filter, t_from, t_to, started, ended, status, compared";
    let rows = rows.join(" UNION ALL ");
    record::ch(&db, &format!("INSERT INTO sessions ({columns}) {rows}")).await;
    let probe = Probe {
        history_filter: None,
        class: Some(bigbrotr_core::Class::Nip77),
        probed_at: Some(SystemTime::now()),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
        again_at: None,
    };
    let probed = db.store().write_probe(relay, SystemTime::now(), &probe);
    probed.await.unwrap();

    let env = since_in(env(&db, &urls), &date[..7]);
    let collect = Role::spawn(&env, &[], Stdio::null());
    let audits = format!(
        "SELECT count() FROM sessions FINAL WHERE status = 'ok' AND compared > 0 AND JSONExtractBool(filter, 'audit') \
         AND t_from <= {since} AND id > 3"
    );
    wait_until("the audit of the month", &collect, || async {
        count(&db, &audits).await > 0
    })
    .await;
    let (exit, log) = collect.term().await;
    assert!(exit.success(), "{log}");

    let url_of_db = db.postgres_url();
    let job = Job {
        store: db.store(),
        postgres_url: &url_of_db,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    let closed = SystemTime::now() + Duration::from_secs(2 * 86_400);
    for tables in [
        &["current", "deletion", "relay_day", "write_relay_span"][..],
        &["deletion_compliance"],
    ] {
        let ran = statistics::run(job, tables, Removed::Keep, closed, 1_000_000_u64).await;
        let ran = ran.unwrap().unwrap();
        assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    }

    let surfaces = Surfaces::new(&db).await;
    let bearer = format!("Authorization: Bearer {}", ops());
    let got = |path: &str| {
        let (status, _, body) = page(surfaces.addr, path, &[&bearer]);
        assert_eq!(status, 200, "{path}: {body}");
        body
    };
    let json = |path: &str| -> Value { serde_json::from_str(&got(path)).unwrap() };
    for (e, presence, cause, says) in [
        (
            &served,
            "served",
            None,
            "not returned when asked by 0 relays · still served by 1 · still announced by 0 · unknown 0",
        ),
        (
            &deleted,
            "absent",
            Some("deleted"),
            "not returned when asked by 1 relay · still served by 0 · still announced by 0 · unknown 0",
        ),
    ] {
        let id = hex::encode(e.id.0);
        let counts = &json(&format!("/v1/events/{id}"))["presence"];
        assert_eq!(counts[presence], 1, "{id}: {counts}");
        assert_eq!(counts["gone"], u64::from(cause.is_some()), "{id}: {counts}");
        assert_eq!(
            counts["gone_by_cause"]["deleted"], counts["gone"],
            "{id}: {counts}"
        );
        let relays = json(&format!("/v1/events/{id}/relays?presence={presence}"));
        let item = &relays["items"][0];
        assert_eq!(item["presence"], presence, "{id}: {relays}");
        assert_eq!(
            item["proof"]["transition"]["cause"].as_str(),
            cause,
            "{id}: {relays}"
        );
        let html = words(&got(&format!("/events/{id}")));
        assert!(
            html.contains(says),
            "{id}: the page does not say {says}: {html}"
        );
    }
    let doc = json(&format!(
        "/v1/stats/deletion-compliance?month={}",
        &date[..7]
    ));
    let items = doc["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{doc}");
    let classes = [
        "told",
        "still_served",
        "still_announced",
        "removed",
        "unknown",
    ];
    assert_eq!(
        classes.map(|c| items[0][c].as_u64()),
        [2, 1, 0, 1, 0].map(Some),
        "{doc}"
    );
}

/// `env` with `since`, a month, in its file.
fn since_in(mut env: Vec<(&'static str, String)>, month: &str) -> Vec<(&'static str, String)> {
    for (_, value) in env.iter_mut().filter(|(key, _)| *key == "BIGBROTR_CONFIG") {
        let file = std::fs::read_to_string(&*value).unwrap();
        let since = format!("[collect]\nsince = \"{month}-01\"\n");
        *value = value.replace(".toml", "-since.toml");
        std::fs::write(&*value, file.replacen("[collect]\n", &since, 1)).unwrap();
    }
    env
}
