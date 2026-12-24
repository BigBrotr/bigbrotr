//! collect against strfry, a relay that this project did not write (docs/spec/code.md#real-relay). The source of truth
//! of each test is strfry itself: what its `scan` lists, beside the list that the test wrote by hand of the events that
//! it published. The replay relays share a crate and an idea of a relay with the client of `net`; strfry shares neither.

use std::collections::BTreeSet;
use std::process::{Command, Stdio};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::{SYNTHETIC_KINDS, keys, signed, synthetic_at};
use bigbrotr_replay::{Class, Nip77};
use bigbrotr_store::testkit::TempDb;

use super::admit::{canon_loader, presence, with_kinds};
use super::common::role::{Collect, count, env, live_open, wait_until};
use super::common::strfry::Strfry;
use super::flow::probed;
use super::history::history_env;
use super::start::now_ms;
use super::{assert_doctor_zero, live_only};

const HOUR: u64 = 3_600;
/// Of an ephemeral kind (NIP-01: 20000 to 29999).
const EPHEMERAL: u16 = 21_000;

fn now_s() -> u64 {
    u64::try_from(now_ms()).unwrap() / 1_000
}

/// An event of the first test key.
fn event(kind: u16, at: u64, tags: &[[&str; 2]], content: &str) -> Event {
    let tags = tags.iter().map(|t| t.map(str::to_owned).to_vec()).collect();
    signed(&keys()[0], at, Kind(kind), tags, content.to_owned())
}

fn hex(e: &Event) -> String {
    hex::encode(e.id.0)
}

fn ids<'a>(events: impl IntoIterator<Item = &'a Event>) -> BTreeSet<String> {
    events.into_iter().map(hex).collect()
}

/// One strfry with `habits` under two names, the first of class `nip77` and the second `paged` in the registry: collect
/// reads the same events of the same relay by each method of history. The URLs, and the registry ids.
async fn by_both_methods(
    db: &TempDb,
    habits: &'static [(&'static str, &'static str)],
) -> (Strfry, Vec<String>, Vec<u32>) {
    let strfry = Strfry::start(habits).await;
    let urls = vec![strfry.url("nip77"), strfry.url("paged")];
    let classes = [Class::Nip77(Nip77::default()), Class::Paged];
    let relays = probed(db, &urls, &classes).await;
    (strfry, urls, relays)
}

/// Waits until the `ok` history sessions of each of the two relays cover every second from `oldest` to `newest`. A
/// session lies in one month (docs/spec/collect.md#scheduler, rule 2), so at the start of a month there are two.
async fn collected(db: &TempDb, c: &Collect, oldest: u64, newest: u64) {
    let (end, seconds) = (newest + 1, newest + 1 - oldest);
    let sql = format!(
        "SELECT count() FROM (SELECT relay FROM sessions FINAL WHERE method IN ('req', 'neg') AND status = 'ok' \
         AND t_from < {end} AND t_to > {oldest} GROUP BY relay \
         HAVING sum(least(t_to, {end}) - greatest(t_from, {oldest})) = {seconds})"
    );
    wait_until("history covered both relays", c, || async {
        count(db, &sql).await == 2
    })
    .await;
}

/// Two days of the month before this one: their first second, and its date. They lie in one month on every date, so
/// history asks them in one session of the same requests: over a border of two months the second session starts at a
/// later step of the plan, up to 30 s after the first ends.
async fn days_of_last_month(db: &TempDb) -> (u64, String) {
    db.clickhouse()
        .query(
            "SELECT toUInt64(toUnixTimestamp(toDateTime(day, 'UTC'))), toString(day) \
             FROM (SELECT toStartOfMonth(now('UTC')) - 20 AS day)",
        )
        .fetch_one()
        .await
        .unwrap()
}

/// The record of a collect that has asked both relays all above `top`: the cursor of each stands there, and an `ok`
/// session holds the rest up to now, so history goes on below `top` and no revisit is due.
async fn read_down_to(db: &TempDb, relays: &[u32], top: u64) {
    for (&relay, method) in relays.iter().zip(["neg", "req"]) {
        let id: i64 = db
            .postgres()
            .query_one(
                "INSERT INTO cursor (relay, stream, pos) VALUES ($1, 'history', $2) RETURNING nextval('session_id')",
                &[&i32::try_from(relay).unwrap(), &i64::try_from(top).unwrap()],
            )
            .await
            .unwrap()
            .get(0);
        db.clickhouse()
            .query(
                "INSERT INTO sessions (id, relay, method, t_from, t_to, started, ended, status) \
                 SELECT ? * 1000, ?, ?, ?, toUnixTimestamp(now()), now(), now(), 'ok'",
            )
            .bind(id)
            .bind(relay)
            .bind(method)
            .bind(top)
            .execute()
            .await
            .unwrap();
    }
}

/// A clean stop, and the invariants of `doctor` after it.
async fn stopped(db: &TempDb, c: Collect) {
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_doctor_zero(db);
}

/// The ids, in hex, of the bodies that `relay` served to collect, by `method`.
async fn served(db: &TempDb, relay: u32, method: &str) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ? AND method = ?")
        .bind(relay)
        .bind(method)
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The ids, in hex, of the events that `relay` served or announced to collect.
async fn sighted(db: &TempDb, relay: u32) -> BTreeSet<String> {
    let (req, neg) = (
        served(db, relay, "req").await,
        served(db, relay, "neg").await,
    );
    req.union(&neg).cloned().collect()
}

/// The ids, in hex, of the events of the record.
async fn stored(db: &TempDb) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM events")
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The closed history sessions that asked a window above `oldest`, a live recovery not, with one row for those of a
/// relay, a method and a status: the ids announced and not served, the size of the set of the relay (`neg`), and the
/// copies that collect dropped as `skipped`. The month before `oldest` holds no event, and a stop can cut its session.
async fn sessions(db: &TempDb, oldest: u64) -> Vec<(u32, String, String, u64, u64, u64)> {
    db.clickhouse()
        .query(
            "SELECT relay, toString(method) AS m, toString(status) AS s, sum(missing + length(unserved)), \
             sum(remote_ids), sum(rejected['skipped']) FROM sessions FINAL \
             WHERE method IN ('req', 'neg') AND status != 'open' AND t_to <= toUnixTimestamp(started) AND t_to > ? \
             GROUP BY relay, m, s ORDER BY relay, m, s",
        )
        .bind(oldest)
        .fetch_all()
        .await
        .unwrap()
}

/// A row of `sessions` that ended `ok` and got each body that it asked for.
fn ok(relay: u32, method: &str, set: usize, skipped: u64) -> (u32, String, String, u64, u64, u64) {
    let set = u64::try_from(set).unwrap();
    (relay, method.to_owned(), "ok".to_owned(), 0, set, skipped)
}

// real::strfry_history. Property: the NIP-77 history and the paged history of the same events end `ok`, each past a
// limit of strfry: it refuses a reconciliation above 300 events (`maxSyncEvents`) and ends an answer at 500. The record
// holds for each of the two exactly what strfry keeps, so no replaced version and no deleted event. `relay check` finds
// the class `nip77`. collect keeps a list of kinds, so its filter names them: strfry holds the reconciliation of its
// whole database ready and refuses no size of it, so a filter with no kind never meets the limit. Source of truth:
// `strfry scan`, which equals the list of this test by NIP-01 and NIP-09, and the line of its log on the refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strfry_history() {
    let db = TempDb::new().await;
    let (strfry, urls, relays) = by_both_methods(&db, &[("STRFRY_MAX_SYNC_EVENTS", "300")]).await;
    let (oldest, since) = days_of_last_month(&db).await;
    let (at, top) = (oldest + 24 * HOUR, oldest + 48 * HOUR);
    read_down_to(&db, &relays, top).await;
    // One each 4 minutes, so that a cut of the window halves its events.
    let mut events: Vec<Event> = (0..700)
        .map(|i| (SYNTHETIC_KINDS[i % 4], u64::try_from(i).unwrap()))
        .map(|(kind, i)| event(kind, oldest + 240 * i, &[], &format!("event {i}")))
        .collect();
    let deleted = event(1, at, &[], "deleted by its author");
    let gone = [
        event(10_002, at, &[["r", "wss://a.example"]], ""),
        event(30_023, at, &[["d", "a"]], "draft"),
        deleted.clone(),
    ];
    let kept = [
        event(10_002, at + 60, &[["r", "wss://b.example"]], ""),
        event(30_023, at + 60, &[["d", "a"]], "final"),
        event(30_023, at, &[["d", "b"]], "another address"),
        event(5, at + 60, &[["e", &hex(&deleted)]], ""),
    ];
    strfry.publish(&[&events[..], &gone].concat());
    strfry.publish(&kept);
    events.extend(kept);
    let want = ids(&events);
    assert_eq!(strfry.keeps("{}"), want);

    let env = env(&db, &urls);
    let kinds: String = (SYNTHETIC_KINDS.iter())
        .chain(&[5, 10_002, 30_023])
        .map(|k| format!("\"{k}\" = \"full\"\n"))
        .collect();
    let kinds = format!("encrypted = \"skip\"\n{kinds}");
    let file = format!("since = \"{since}\"\ndefault = \"skip\"\n");
    let c = with_kinds(env.clone(), "kept", &file, &kinds);
    collected(&db, &c, oldest, top - 1).await;
    stopped(&db, c).await;
    let ended = [
        ok(relays[0], "neg", want.len(), 0),
        ok(relays[1], "req", 0, 0),
    ];
    assert_eq!(sessions(&db, oldest).await, ended);
    let refused = "negentropy QUERY size exceeded 300";
    assert!(strfry.log().contains(refused), "{}", strfry.log());
    for relay in relays {
        assert_eq!(sighted(&db, relay).await, want);
    }
    assert_eq!(stored(&db).await, want);

    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["relay", "check", &urls[0], "--json"])
        .envs(env)
        .output()
        .unwrap();
    let probe: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(probe["class"], "nip77", "{probe}");
}

// real::strfry_ephemeral_in_the_window. Property: ephemeral events that strfry lists and serves are no fault of it. The
// NIP-77 session names 200 of them, two thirds of its set, gets the body of each once, drops it and counts none as
// unserved; it asks no second of the last 10 minutes, so not the 200 that are younger than 300 s. The paged session
// asks up to the clock and gets all 400. Both end `ok`, and the record holds the regular events only. This strfry
// keeps an ephemeral event for an hour, not for 300 s: so the older ones are there, and none goes during the test.
// Source of truth: `strfry scan` before and after the sessions; docs/spec/collect.md#settled-top.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strfry_ephemeral_in_the_window() {
    let db = TempDb::new().await;
    let habits = &[
        ("STRFRY_EPHEMERAL_MAX_AGE", "3600"),
        ("STRFRY_EPHEMERAL_LIFETIME", "3600"),
    ];
    let (strfry, urls, relays) = by_both_methods(&db, habits).await;
    // These events lie at the clock. In the first 17 minutes of a month (UTC) they lie in two, and the test takes one
    // step of the plan more, up to 30 s.
    let now = now_s();
    let of_a_moment = |from: u64| (from..from + 200).map(|at| event(EPHEMERAL, at, &[], ""));
    let ephemeral: Vec<Event> = (of_a_moment(now - 900))
        .chain(of_a_moment(now - 200))
        .collect();
    // With them one answer of strfry, 500 events: a second page would bring the last second of the first one again.
    let oldest = now - 1_000;
    let events = synthetic_at(100, oldest);
    strfry.publish(&ephemeral);
    strfry.publish(&events);
    let listed = || strfry.keeps(&format!(r#"{{"kinds":[{EPHEMERAL}]}}"#));
    assert_eq!(listed(), ids(&ephemeral));

    let c = Collect::spawn(&history_env(&db, &urls), &[], Stdio::null());
    collected(&db, &c, oldest, now - 700).await;
    stopped(&db, c).await;
    assert_eq!(listed(), ids(&ephemeral));
    let ended = [
        ok(relays[0], "neg", events.len() + 200, 200),
        ok(relays[1], "req", 0, 400),
    ];
    assert_eq!(sessions(&db, oldest).await, ended);
    for relay in relays {
        assert_eq!(sighted(&db, relay).await, ids(&events));
    }
    assert_eq!(stored(&db).await, ids(&events));
}

// real::strfry_replaced_versions. Property: the versions of a replaceable and of an addressable event that came live, and
// that their author replaced before history asked their second, make no history session `inconsistent`, by NIP-77 or
// by pages, and `bb.presence` calls none of them absent. An event that its author deleted meanwhile is the one that
// each session asks by its id, and strfry does not serve it. Source of truth: `strfry scan`, which keeps only the new
// versions and the deletion; docs/spec/collect.md#spot-checks, docs/spec/data.md#presence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strfry_replaced_versions() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let (strfry, urls, relays) = by_both_methods(&db, &[]).await;
    // Just above the hour below which no id is asked. The paged relay is asked the seconds before the second start of
    // collect first, so the events lie in the same session as these. In the first 62 minutes of a month (UTC) they do
    // not, and the test takes up to two steps of the plan more, 30 s each.
    let at = now_s() - HOUR - 100;
    let deleted = event(1, at, &[], "deleted by its author");
    let old = [
        event(10_002, at, &[["r", "wss://a.example"]], ""),
        event(30_023, at, &[["d", "a"]], "draft"),
        deleted.clone(),
    ];
    let new = [
        event(10_002, at + 60, &[["r", "wss://b.example"]], ""),
        event(30_023, at + 60, &[["d", "a"]], "final"),
        event(5, at + 60, &[["e", &hex(&deleted)]], ""),
    ];
    let c = live_only(&db, &urls);
    live_open(&db, &c, 2).await;
    strfry.publish(&old);
    let live = "SELECT uniqExact(id, relay) FROM sightings WHERE method = 'live'";
    wait_until("the old versions came live", &c, || async {
        count(&db, live).await == 6
    })
    .await;
    stopped(&db, c).await;
    strfry.publish(&new);
    assert_eq!(strfry.keeps("{}"), ids(&new));

    let c = Collect::spawn(&history_env(&db, &urls), &[], Stdio::null());
    collected(&db, &c, at, at + 60).await;
    stopped(&db, c).await;
    let ended = [
        ok(relays[0], "neg", new.len(), 0),
        ok(relays[1], "req", 0, 0),
    ];
    assert_eq!(sessions(&db, at).await, ended);
    let asked: Vec<(u32, String, String)> = db
        .clickhouse()
        .query(
            "SELECT relay, lower(hex(id)), toString(outcome) FROM samples FINAL WHERE claim = 'known' ORDER BY relay",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        asked,
        [0, 1].map(|r| (relays[r], hex(&deleted), "not_served".to_owned()))
    );
    // One version of each kind, one on each relay: a read of the view takes seconds on a busy host.
    for ((url, relay), version) in urls.iter().zip(relays).zip(&old) {
        assert_eq!(sighted(&db, relay).await, ids(&new));
        let url = canonical(url).unwrap();
        let (word, _, proof) = presence(&db, url.as_str(), version, now_ms()).await;
        assert_eq!(word, "served", "{url} kind {}: {proof}", version.kind.0);
    }
}

// real::strfry_live. Property: live loses no event over a restart of the relay. The events before it come live. strfry
// stops, so it ends the socket, starts again and takes events that no live subscription sees: the recovery after the
// reconnection brings them. The events after it come live again. Source of truth: `strfry scan`, which keeps the three
// lots.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strfry_live() {
    let db = TempDb::new().await;
    let strfry = Strfry::start(&[]).await;
    let c = live_only(&db, &[strfry.url("live")]);
    live_open(&db, &c, 1).await;
    // Events of the last 100 s: a recovery asks from 120 s before the end of the live session, so those that live
    // misses are made after that end, however long the stop takes.
    let fresh = || synthetic_at(100, now_s() - 100);
    let came = |method: &'static str, events: &[Event]| {
        let (db, events) = (&db, ids(events));
        async move { served(db, 1, method).await.is_superset(&events) }
    };
    let before = fresh();
    strfry.publish(&before);
    wait_until("the events come live", &c, || came("live", &before)).await;
    let missed = strfry.restart(fresh);
    wait_until("the recovery brings what live missed", &c, || {
        came("req", &missed)
    })
    .await;
    let after = fresh();
    strfry.publish(&after);
    wait_until("the events come live again", &c, || came("live", &after)).await;
    stopped(&db, c).await;
    assert!(served(&db, 1, "live").await.is_disjoint(&ids(&missed)));
    let all = ids(before.iter().chain(&missed).chain(&after));
    assert_eq!(strfry.keeps("{}"), all);
    assert_eq!(stored(&db).await, all);
}
