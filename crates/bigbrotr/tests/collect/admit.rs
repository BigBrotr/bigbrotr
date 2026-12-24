//! Admission in the process: real actors, the stage and the chain against replay relays, the hostile ones among
//! them (docs/spec/collect.md#verification, #dedupe-map, #levels). The record is read with the SQL of this file.

use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, EventId, Kind};
use bigbrotr_replay::fixtures::{keys, signed, synthetic, synthetic_at};
use bigbrotr_replay::loadtest::row5;
use bigbrotr_replay::tap::Tap;
use bigbrotr_replay::{Class, Config, Hostile, Nip77, Rate, Server};
use bigbrotr_store::migrations::Target;
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, RELAYS_AT, count, live_open, replay, urls, wait_until};
use super::flow::{history_done, probed};
use super::history::history_env;
use super::live::closes_lists;
use super::{assert_doctor_zero, assert_invariants_zero, env, invariants, live_only};

/// The messages that a `Malformed` relay sends first on each `REQ`: one per reject reason of the verification chain
/// (`bad_json`, `duplicate_key`, `missing_field`, `bad_field`, `too_large`, `bad_id`, `bad_sig`), then one valid copy
/// with an unknown key (the doc of `Hostile::Malformed`).
const MALFORMED: u64 = 8;

// Property: every message that a relay sent as an event has one verdict in the session rows (admitted, or one count
// by reason, `too_large` by kind), so the counts sum to the messages sent; an event that one relay gave and three
// more give later, at once, has one body row and one sighting per relay.
// Source of truth: the push list of the replay server and the mode text of `Hostile::Malformed` (8 messages on the
// live `REQ`); `count()` of `events` without FINAL, which shows a repeated body row before a merge.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verdicts_sum_to_copies_read() {
    let db = TempDb::new().await;
    let corpus = synthetic(3);
    let net = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: corpus.clone(),
            relays: 3,
            rate: Rate::off(),
            hostile: vec![Hostile::Malformed],
            classes: Vec::new(),
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 4).await;

    // Events of now: the `Malformed` relay sent events on the live `REQ` with `limit:0`, so the actor asked it again
    // with `since` now, and an older event would be outside that filter.
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let events = synthetic_at(50, now_s);
    // Relay 0 first, until its copies are in an acknowledged epoch; then the other three at once: their copies are
    // known ids, in a later epoch than the body.
    for e in &events {
        net.publish(0, e.clone());
    }
    wait_until("the first copies are live sightings", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await >= 50
    })
    .await;
    for e in &events {
        for r in 1..4 {
            net.publish(r, e.clone());
        }
    }
    let pushed = u64::try_from(net.pushed().len()).unwrap();
    assert_eq!(pushed, 200);
    wait_until("every pushed copy is a live sighting", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await >= pushed
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let verdicts = count(
        &db,
        "SELECT sum(found) + sum(arraySum(mapValues(rejected))) FROM sessions FINAL WHERE status != 'open'",
    )
    .await;
    assert_eq!(verdicts, pushed + MALFORMED);
    // One oversized message: one count, under the kind of the stored event it was made from.
    let large: Vec<(String, u64)> = db
        .clickhouse()
        .query(
            "SELECT k, sum(v) FROM sessions FINAL ARRAY JOIN mapKeys(rejected) AS k, mapValues(rejected) AS v \
             WHERE startsWith(k, 'too_large') GROUP BY k",
        )
        .fetch_all()
        .await
        .unwrap();
    let kinds: Vec<String> = corpus
        .iter()
        .map(|e| format!("too_large:{}", e.kind.0))
        .collect();
    assert!(
        matches!(&large[..], [(k, 1)] if kinds.contains(k)),
        "{large:?}"
    );
    // 50 pushed ids and the copy with the extra key: each one body row, never one per relay.
    assert_eq!(count(&db, "SELECT count() FROM events").await, 51);
    assert_eq!(
        count(&db, "SELECT count() FROM sightings").await,
        pushed + 1
    );
    assert_invariants_zero(&invariants(&db).await, &log);
}

// Property: collect admits with the kind policy of v0.2: an ephemeral kind is `skip`, so its copy is counted
// `skipped` before any check, also with a false signature (never `bad_sig`), and leaves no row; the other kinds are
// stored at `full`. The relay takes no list of kinds, so live asks it for all of them and the ephemeral copy comes.
// Source of truth: docs/spec/collect.md#verification (`skipped` counted before any check), docs/spec/config.md#kinds
// (an ephemeral kind that no rule names is `skip`; the file of this test has no rule), and the events published here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ephemeral_kinds_skipped() {
    let db = TempDb::new().await;
    let net = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let tap = Tap::play(net.addr(0), closes_lists(|_| true, "error: too many kinds")).await;
    let c = live_only(&db, &[format!("ws://r0.replay.test:{}", tap.addr.port())]);
    live_open(&db, &c, 1).await;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let events = synthetic_at(3, now_s);
    // The id of the new content under kind 20001, and the signature of the old id: false.
    let mut ephemeral = events[0].clone();
    ephemeral.kind = Kind(20_001);
    ephemeral.id = ephemeral.computed_id();
    // One socket keeps its order: once the two later copies are sightings, the first was counted.
    for e in [&ephemeral, &events[1], &events[2]] {
        net.publish(0, e.clone());
    }
    wait_until("the stored kinds are sightings", &c, || async {
        count(&db, "SELECT count() FROM sightings").await >= 2
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let rejected = |key: &'static str| {
        let db = &db;
        async move {
            count(
                db,
                &format!(
                    "SELECT sum(rejected['{key}']) FROM sessions FINAL WHERE status != 'open'"
                ),
            )
            .await
        }
    };
    assert_eq!(rejected("skipped").await, 1);
    assert_eq!(rejected("bad_sig").await, 0);
    assert_eq!(
        count(&db, "SELECT count() FROM events WHERE level = 'full'").await,
        2
    );
    assert_eq!(count(&db, "SELECT count() FROM events").await, 2);
    assert_eq!(count(&db, "SELECT count() FROM sightings").await, 2);
}

/// collect with the environment `env`, whose file gets the lines `collect` in `[collect]` and `[collect.kinds]` holding
/// `kinds`, written beside it under `name`.
pub(super) fn with_kinds(
    mut env: Vec<(&'static str, String)>,
    name: &str,
    collect: &str,
    kinds: &str,
) -> Collect {
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            let file = std::fs::read_to_string(&*value).unwrap().replacen(
                "[collect]\n",
                &format!("[collect]\n{collect}"),
                1,
            );
            let path = value.replace(".toml", &format!("-{name}.toml"));
            std::fs::write(&path, format!("{file}\n[collect.kinds]\n{kinds}")).unwrap();
            *value = path;
        }
    }
    Collect::spawn(&env, &[], Stdio::null())
}

/// `(kind, level, content, signature as hex)` of each body row of `ids`.
async fn bodies(db: &TempDb, ids: &[EventId]) -> Vec<(u16, String, String, String)> {
    let list: Vec<String> = ids
        .iter()
        .map(|id| format!("unhex('{}')", hex::encode(id.0)))
        .collect();
    db.clickhouse()
        .query(&format!(
            "SELECT kind, toString(level), content, lower(hex(sig)) FROM events FINAL WHERE id IN ({})",
            list.join(", ")
        ))
        .fetch_all::<(u16, String, String, String)>()
        .await
        .unwrap()
}

/// What admission keeps of `e` at `level` (docs/spec/collect.md#levels): all of it at `full`; all but the content at
/// `lean`, so tags and signature stay; at `meta` id, author, kind, time and at most two tags, so no signature.
fn kept(e: &Event, level: &str) -> (u16, String, String, String) {
    let content = if level == "full" {
        e.content.clone()
    } else {
        String::new()
    };
    let sig = if level == "meta" { [0; 64] } else { e.sig };
    (e.kind.0, level.to_owned(), content, hex::encode(sig))
}

// Property: admission stores each copy at the level of its kind in `[collect.kinds]`: kinds 4 and 1059 of the
// `encrypted` group at `encrypted = "lean"` keep their signature and tags and lose their content; a kind rule
// `"4" = "full"` beats the group, so kind 4 keeps its content after a restart while kind 1059 stays `lean`; the kinds
// outside the group take the default, kind 30078 of the restricted set too: `full` in the first two rounds and `meta`
// after a restart with `default = "meta"`, while the group stays `lean`. Restricted: the events of kinds 4 and 1059
// are `p`-tagged to a key that is no session's, as the restricted events of the load test; collect stores them all
// the same (the group decides storage only, the restricted set decides only what a session may sample). Sources of
// truth: docs/spec/config.md#kinds (precedence) and #encrypted, docs/spec/collect.md#levels (what `lean` keeps) and
// #restricted (kinds 4, 1059, 78 and 30078); the signed events published here; the body rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encrypted_group() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // Kinds 4 and 1059 of the last 24 h, as the load test makes them.
    let restricted = row5::corpus(now_s);
    let (mut fours, mut wraps) = (Vec::new(), Vec::new());
    for e in restricted
        .events
        .into_iter()
        .filter(|e| restricted.restricted.contains(&e.id))
    {
        if e.kind == Kind(4) {
            &mut fours
        } else {
            &mut wraps
        }
        .push(e);
    }
    assert!(fours.len() >= 3 && wraps.len() >= 3);
    let open = synthetic_at(6, now_s);
    // Kind 30078 (NIP-78 application data): in the restricted set, outside the group.
    let app = |round: usize| {
        signed(
            &keys()[0],
            now_s,
            Kind(30_078),
            vec![vec!["d".to_owned(), format!("app {round}")]],
            format!("application data {round}"),
        )
    };

    // Each round: its name, the lines of `[collect]` and of `[collect.kinds]`, and the level of kind 4 and of the kinds
    // outside the group.
    let settings = [
        ("lean", "", "encrypted = \"lean\"\n", ("lean", "full")),
        (
            "four",
            "",
            "encrypted = \"lean\"\n\"4\" = \"full\"\n",
            ("full", "full"),
        ),
        (
            "meta",
            "default = \"meta\"\n",
            "encrypted = \"lean\"\n",
            ("lean", "meta"),
        ),
    ];
    let mut rounds = Vec::new();
    for (round, (name, collect, kinds, _)) in settings.into_iter().enumerate() {
        let events: Vec<Event> = [
            fours[round].clone(),
            wraps[round].clone(),
            open[2 * round].clone(),
            open[2 * round + 1].clone(),
            app(round),
        ]
        .into();
        let c = with_kinds(env(&db, &urls(&net)), name, collect, kinds);
        live_open(&db, &c, 1).await;
        for e in &events {
            net.publish(0, e.clone());
        }
        let ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
        wait_until("the five bodies are written", &c, || async {
            bodies(&db, &ids).await.len() == 5
        })
        .await;
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        rounds.push((events, bodies(&db, &ids).await));
    }

    for (round, ((events, got), (.., (four, other)))) in rounds.iter().zip(settings).enumerate() {
        assert!(events.iter().all(|e| !e.content.is_empty()));
        let mut want = vec![
            kept(&events[0], four),
            kept(&events[1], "lean"),
            kept(&events[2], other),
            kept(&events[3], other),
            kept(&events[4], other),
        ];
        want.sort();
        let mut got = got.clone();
        got.sort();
        assert_eq!(got, want, "round {round}");
    }
    let tags = count(
        &db,
        "SELECT count() FROM events FINAL WHERE kind IN (4, 1059) AND length(tags) = 1",
    )
    .await;
    assert_eq!(tags, 6, "lean keeps the tags");
    assert_invariants_zero(&invariants(&db).await, "");
}

// Property: with `provenance = "off"` collect writes each body once and no relay link of any kind, and the session rows
// still count every copy; back at `"all"` the copies write sightings again and no body twice. 3 NIP-77 replay relays
// hold the same 250 events of 2 days ago, which history asks of all three at once, and push the same 250 events of now
// live, then one marker event each: `events` holds the 500 by `FINAL`, `sightings` and `samples` nothing, and the
// final live rows found 753 copies. Then a restart with `"all"`, the same live events pushed again: 750 live
// sightings, one per relay and id, and `events` holds 503 rows without `FINAL` after both runs (merges stopped, so a
// repeated body would show). Each start wrote one `config_log` row with its provenance and the levels of the file.
// Race: the three relays announce the same ids in one NIP-77 round, so the stage has a `neg` sighting for each relay
// that did not serve the body, which the chain of provenance `off` refuses (exit 1); the three copies of one live id
// come at once on three sockets. Hostile: after the restart every live copy is of a body that the record holds with no
// sighting, which only the fallback read finds. Restricted: collect writes as the ClickHouse user `collect`,
// `config_log` too.
// Source of truth: docs/spec/config.md#provenance ("no sighting at all, and no relay link of any kind"),
// docs/spec/collect.md#levels (the rows `provenance = "off"` and back to `"all"`), docs/spec/data.md#small-record; the
// corpus and push list of the replay server; the rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provenance_off() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // 2 days ago: inside `since = "3 days"`, in a hot month.
    let past = synthetic_at(250, now_s - 172_800);
    let live = synthetic_at(250, now_s);
    // With provenance `off` no row shows a known copy: a marker of each relay, pushed after the live events on its one
    // socket, is a new body once every copy before it was counted.
    let markers = synthetic_at(3, now_s - 3_600);
    let served: Vec<EventId> = past.iter().chain(&live).map(|e| e.id).collect();
    let net = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: past.clone(),
            relays: 3,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![Class::Nip77(Nip77::default()); 3],
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let urls = urls(&net);
    let relays = probed(&db, &urls, &[Class::Nip77(Nip77::default()); 3]).await;
    let publish = || {
        for e in &live {
            for r in 0..3 {
                net.publish(r, e.clone());
            }
        }
    };

    let off = with_kinds(history_env(&db, &urls), "off", "provenance = \"off\"\n", "");
    live_open(&db, &off, 3).await;
    wait_until("history wrote the 250 bodies and ended", &off, || async {
        count(&db, "SELECT count() FROM events FINAL").await == 250
            && history_done(&db, &off, &relays).await
    })
    .await;
    publish();
    for (r, m) in markers.iter().enumerate() {
        net.publish(r, m.clone());
    }
    let marked: Vec<EventId> = markers.iter().map(|e| e.id).collect();
    wait_until("the marker of each relay is a body", &off, || async {
        bodies(&db, &marked).await.len() == 3
    })
    .await;
    let (status, log) = off.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(bodies(&db, &served).await.len(), 500);
    assert_eq!(count(&db, "SELECT count() FROM sightings").await, 0);
    assert_eq!(count(&db, "SELECT count() FROM samples").await, 0);
    assert_eq!(
        count(
            &db,
            "SELECT sum(found) FROM sessions FINAL WHERE method = 'live' AND status != 'open'"
        )
        .await,
        753,
        "the copies counted"
    );

    let all = with_kinds(history_env(&db, &urls), "all", "provenance = \"all\"\n", "");
    live_open(&db, &all, 3).await;
    publish();
    let sighted =
        "SELECT count() FROM (SELECT DISTINCT id, relay FROM sightings WHERE method = 'live')";
    wait_until("every live copy is a sighting", &all, || async {
        count(&db, sighted).await >= 750
    })
    .await;
    let (status, log) = all.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(count(&db, sighted).await, 750);
    assert_eq!(
        count(&db, "SELECT count() FROM events").await,
        503,
        "a second body row"
    );

    let rows: Vec<(String, String)> = db
        .clickhouse()
        .query("SELECT toString(provenance), levels FROM config_log ORDER BY at")
        .fetch_all()
        .await
        .unwrap();
    let levels = r#"{"default":"full","encrypted":"lean"}"#.to_owned();
    assert_eq!(
        rows,
        [
            ("off".to_owned(), levels.clone()),
            ("all".to_owned(), levels)
        ]
    );
    assert_eq!(
        count(&db, "SELECT uniqExact(config_hash) FROM config_log").await,
        2
    );
}

/// A replay relay `<name>0.replay.test` with a server of its own, so it holds `corpus` and no other event; its class
/// `paged` is written as a probe of now, so the first plan step of collect walks its history at once. Its URL, its
/// canonical URL and its registry id.
async fn paged(
    db: &TempDb,
    name: &str,
    corpus: Vec<Event>,
) -> (bigbrotr_replay::Handle, String, String, u32) {
    let net = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus,
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![Class::Paged],
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let url = urls(&net)[0].replacen("ws://r0.", &format!("ws://{name}0."), 1);
    let canonical = canonical(&url).unwrap();
    let relay = db.store().relay_id(&canonical, "operator").await.unwrap();
    let probe = Probe {
        class: Some(bigbrotr_core::Class::Paged),
        probed_at: Some(SystemTime::now()),
        page: Some(500),
        auth_required: Some(false),
        broad_filters_refused: None,
    };
    db.store()
        .write_probe(relay, SystemTime::now(), &probe)
        .await
        .unwrap();
    (net, url, canonical.as_str().to_owned(), relay.0)
}

/// The source user of the dictionary `canon`, which `bb.presence` reads: an installation defines it in
/// deploy/clickhouse/users.d; here it reads the `relay_canon` of the test database.
pub(super) async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
}

/// The answer of `bb.presence` for `e` on the canonical relay `url` at `at_ms`, read as the reader of the test
/// (`TempDb::reader`): presence, reason and proof.
pub(super) async fn presence(
    db: &TempDb,
    url: &str,
    e: &Event,
    at_ms: i64,
) -> (String, Option<String>, String) {
    let target = Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    };
    db.clickhouse_as(&db.reader().await)
        .query(&target.statement(&format!(
            "SELECT presence, reason, proof FROM bb.presence(relay = '{url}', id = '{}', at = {at_ms})",
            hex::encode(e.id.0)
        )))
        .fetch_one()
        .await
        .unwrap()
}

/// The id of the newest closed `req` session of `relay` whose written window holds the second `at`.
async fn covering(db: &TempDb, relay: u32, at: u64) -> Option<u64> {
    db.clickhouse()
        .query(
            "SELECT id FROM sessions FINAL WHERE relay = ? AND method = 'req' AND status != 'open' \
             AND t_from <= ? AND ? < t_to ORDER BY ended DESC LIMIT 1",
        )
        .bind(relay)
        .bind(at)
        .bind(at)
        .fetch_optional()
        .await
        .unwrap()
}

/// The sightings of `e` on `relay`.
async fn sightings_of(db: &TempDb, relay: u32, e: &Event) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM sightings WHERE relay = ? AND id = unhex(?)")
        .bind(relay)
        .bind(hex::encode(e.id.0))
        .fetch_one()
        .await
        .unwrap()
}

// Property: a kind at `skip` never answers `absent` for a relay that served it (docs/spec/data.md#presence: a session
// proves the absence of E only with "the kind of E not skipped in its filter"; docs/spec/collect.md#levels: `skip`,
// "its absence stays unknown"). The sequence of the review of #1705: (1) with `encrypted = "lean"` collect stores E,
// of kind 30024 of the group, and E7, of kind 7, from relay A only, with G (kind 1) that only A holds; (2) the file
// changes to `encrypted = "skip"` and collect restarts on relay B; (3) history walks B over the window of E, B serves
// E, admission counts it `skipped` and writes no sighting, and the walk ends `ok`; (4) `bb.presence` answers
// `unknown` / `not_provable` for (E, B), with that session as its proof, while the same session proves G `absent`
// and F, which B also serves, is `served`. Again on relay C with `default = "skip"`, `encrypted = "skip"` and only
// `"1" = "full"`: the walk lists the kept kind (`"kinds":[1]`, docs/spec/config.md#filters), so C sends no event of
// kind 7, and the note is `kept`: E7, which C holds, is `unknown`, G `absent`. Hostile: B serves a kind that the
// policy skips, in a walk that asks every kind, as the oldest event of the window. Race: the rule changes across a restart while the record holds E;
// every row of the proving session carries the note (the open one too, while no merge removed it), so the row that
// the merge keeps reads the same. Restricted: collect writes as the ClickHouse user `collect`, the view is read as
// `reader`; the note skips kinds 4 and 1059 of the group too. Source of truth: the corpus given to each replay relay;
// the skipped runs written here from the table of docs/spec/config.md#encrypted and the ephemeral kinds of
// docs/spec/collect.md#levels, in the run form of docs/spec/collect.md#sessions; the session rows read by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skip_rule_never_proves_absence() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // 2.5 days ago: inside `since = "3 days"`, in a hot month. E is the oldest event of B: the last page of its walk
    // holds only a skipped copy, and the walk still ends `ok` and covers it (#1784).
    let at = now_s - 216_000;
    let key = &keys()[0];
    let e = signed(key, at, Kind(30_024), Vec::new(), "a draft".to_owned());
    let f = signed(key, at + 1, Kind(1), Vec::new(), "on b and c".to_owned());
    let e7 = signed(key, at + 2, Kind(7), Vec::new(), "+".to_owned());
    let g = signed(key, at + 3, Kind(1), Vec::new(), "only on a".to_owned());
    let (_a_net, a_url, a, _) = paged(&db, "a", vec![e.clone(), e7.clone(), g.clone()]).await;
    let (_b_net, b_url, b, b_id) = paged(&db, "b", vec![e.clone(), f.clone()]).await;
    let (_c_net, c_url, c, c_id) = paged(&db, "c", vec![e7.clone(), f.clone()]).await;

    let first = with_kinds(
        history_env(&db, &[a_url]),
        "a",
        "",
        "encrypted = \"lean\"\n",
    );
    let ids = [e.id, e7.id, g.id];
    wait_until("the bodies of A are written", &first, || async {
        bodies(&db, &ids).await.len() == 3
    })
    .await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let mut stored = bodies(&db, &ids).await;
    stored.sort();
    let mut want = vec![kept(&e, "lean"), kept(&e7, "full"), kept(&g, "full")];
    want.sort();
    assert_eq!(stored, want);

    // Each skip round: the relay, the rule, the event of a skipped kind that it holds, the kinds that its walk asks
    // (`null`: every kind) with the copies that it serves of that event, and the note of its sessions.
    let group = "[[4,4],[13,13],[445,445],[1059,1059],[1234,1234],[7374,7376],[10013,10013],[17375,17375],\
                 [20000,29999],[30024,30024],[31234,31234]]";
    let rounds = [
        (
            "b",
            b_url,
            &b,
            b_id,
            "",
            "encrypted = \"skip\"\n",
            &e,
            ("null", 1),
            ("skipped", group),
        ),
        (
            "c",
            c_url,
            &c,
            c_id,
            "default = \"skip\"\n",
            "encrypted = \"skip\"\n\"1\" = \"full\"\n",
            &e7,
            ("[1]", 0),
            ("kept", "[[1,1]]"),
        ),
    ];
    for (name, url, canonical, relay, collect, kinds, skipped, (asked, served), (key, runs)) in
        rounds
    {
        let process = with_kinds(history_env(&db, &[url]), name, collect, kinds);
        wait_until(
            "a closed walk covers the skipped event and F is sighted",
            &process,
            || async {
                covering(&db, relay, skipped.created_at).await.is_some()
                    && sightings_of(&db, relay, &f).await > 0
            },
        )
        .await;
        let (status, log) = process.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        let session = covering(&db, relay, skipped.created_at).await.unwrap();
        let at_ms = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();

        // A copy of the skipped kind that the relay served is counted; none has a sighting.
        let (status, skipped_n): (String, u32) = db
            .clickhouse()
            .query("SELECT toString(status), rejected['skipped'] FROM sessions FINAL WHERE id = ?")
            .bind(session)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(
            (status.as_str(), skipped_n),
            ("ok", served),
            "session {session}"
        );
        assert_eq!(sightings_of(&db, relay, skipped).await, 0);
        // Every row of the session notes the skipped kinds: the final one, and the open one while no merge removed it.
        let filters: Vec<String> = db
            .clickhouse()
            .query("SELECT filter FROM sessions WHERE id = ?")
            .bind(session)
            .fetch_all()
            .await
            .unwrap();
        assert!(!filters.is_empty());
        let (asked, runs): (serde_json::Value, serde_json::Value) = (
            serde_json::from_str(asked).unwrap(),
            serde_json::from_str(runs).unwrap(),
        );
        for filter in &filters {
            let filter: serde_json::Value = serde_json::from_str(filter).unwrap();
            assert_eq!(
                (&filter["kinds"], &filter[key]),
                (&asked, &runs),
                "{filter}"
            );
        }

        let (word, reason, proof) = presence(&db, canonical, skipped, at_ms).await;
        assert_eq!(
            (word.as_str(), reason.as_deref()),
            ("unknown", Some("not_provable")),
            "{proof}"
        );
        let proof: serde_json::Value = serde_json::from_str(&proof).unwrap();
        assert_eq!(proof["session"]["id"], session, "{proof}");
        assert_eq!(proof["session"]["status"], "ok", "{proof}");
        let (word, ..) = presence(&db, canonical, &g, at_ms).await;
        assert_eq!(
            word, "absent",
            "the same walk proves the absence of a kept kind"
        );
        let (word, ..) = presence(&db, canonical, &f, at_ms).await;
        assert_eq!(word, "served");
        let (word, ..) = presence(&db, &a, skipped, at_ms).await;
        assert_eq!(word, "served");
    }
    // The invariants of `doctor/1` that hold with history: the helper `invariants` counts every history cursor.
    assert_doctor_zero(&db);
}
