//! The presence rule of v0.3 as the views `bb.presence` and `bb.presence_of` give it (docs/spec/data.md#presence).

use bigbrotr_store::testkit::TempDb;

use crate::fixture::{self, AT, C1, E1, E2, E4, E5, E7, E8, F1, HOUR, INS, S0};

/// One answer: relay, presence, reason, absent_as_of in ms, proof.
pub(crate) type Answer = (String, String, String, Option<i64>, String);

pub(crate) async fn presence_of(db: &TempDb, id: &str, at: i64) -> Vec<Answer> {
    db.clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            db,
            &format!(
                "SELECT relay_url, presence, reason, toUnixTimestamp64Milli(absent_as_of), proof \
                 FROM bb.presence_of(id = '{id}', at = {at}) ORDER BY relay_url"
            ),
        ))
        .fetch_all()
        .await
        .unwrap()
}

pub(crate) async fn presence(db: &TempDb, relay: &str, id: &str, at: i64) -> Vec<Answer> {
    db.clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            db,
            &format!(
                "SELECT relay_url, presence, reason, toUnixTimestamp64Milli(absent_as_of), proof \
                 FROM bb.presence(relay_url = '{relay}', id = '{id}', at = {at})"
            ),
        ))
        .fetch_all()
        .await
        .unwrap()
}

pub(crate) fn answer(
    relay: &str,
    presence: &str,
    reason: &str,
    absent_as_of: Option<i64>,
    proof: &str,
) -> Answer {
    (
        relay.to_owned(),
        presence.to_owned(),
        reason.to_owned(),
        absent_as_of,
        proof.to_owned(),
    )
}

/// The proof of a session, as the views write it.
fn session(id: u64, method: &str, t_from: u64, t_to: u64, status: &str, ended_h: i64) -> String {
    format!(
        r#"{{"session":{{"id":{id},"method":"{method}","access":"anon","t_from":{t_from},"t_to":{t_to},"status":"{status}","ended_ms":{}}}}}"#,
        S0 + ended_h * HOUR
    )
}

fn sighting(method: &str, src: u16, first_seen: i64) -> String {
    format!(
        r#"{{"sighting":{{"method":"{method}","access":"anon","src":{src},"first_seen_ms":{first_seen}}}}}"#
    )
}

// Property: bb.presence gives each of the four words and each of the five reasons of unknown by the rule of
// docs/spec/data.md#presence: served from a live, req or import sighting, announced from neg sightings only, absent
// from a closed walk over created_at with absent_as_of the end of the latest such session, and unknown with
// not_asked, refused, not_provable (a skipped kind, by skipped or kept; a saturated second; an inconsistent session),
// restricted_kind (kind 4 under an ok session) and removed (a month of a running prune_log row), while a sighting
// written after the prune day is served. Each answer holds at its instant: earlier, the sessions had not ended and
// the sightings had not arrived. Source of truth: the case table below, written from that section and the fixture.
#[tokio::test]
async fn presence_view_cases() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    fixture::again(&db).await;
    let none = "{}";
    reader_with_its_profile(&db).await;

    assert_eq!(
        presence_of(&db, E1, AT).await,
        [
            answer(
                "wss://a.example",
                "served",
                "",
                None,
                &sighting("live", 0, F1)
            ),
            answer(
                "wss://b.example",
                "served",
                "",
                None,
                &sighting("req", 0, F1 + 2_000)
            ),
            answer(
                "wss://c.example",
                "absent",
                "",
                Some(S0 + 4 * HOUR),
                &session(21, "req", C1 - 1_000, C1 + 1_000, "ok", 4)
            ),
            answer(
                "wss://d.example",
                "unknown",
                "refused",
                None,
                &session(30, "req", C1 + 100, C1 + 100, "refused_auth", 3)
            ),
            answer(
                "wss://e.example",
                "unknown",
                "not_provable",
                None,
                &session(40, "req", C1 - 100, C1 + 100, "ok", 3)
            ),
            answer(
                "wss://f.example",
                "unknown",
                "not_provable",
                None,
                &session(50, "req", C1 - 100, C1 + 100, "saturated", 3)
            ),
            answer(
                "wss://g.example",
                "unknown",
                "not_provable",
                None,
                &session(60, "neg", C1 + 100, C1 + 100, "inconsistent", 3)
            ),
            answer("wss://h.example", "unknown", "not_asked", None, none),
            answer(
                "wss://i.example",
                "unknown",
                "not_provable",
                None,
                &session(80, "req", C1 - 100, C1 + 100, "ok", 3)
            ),
            answer("wss://k.example", "unknown", "not_asked", None, none),
        ]
    );

    // half an hour after the sessions started: every relay is collected, none of their sessions has ended
    let early = S0 + HOUR / 2;
    let words: Vec<(String, String, String)> = presence_of(&db, E1, early)
        .await
        .into_iter()
        .map(|(r, p, x, _, _)| (r, p, x))
        .collect();
    let mut want: Vec<(String, String, String)> = ["c", "d", "e", "f", "g", "h", "i", "k"]
        .iter()
        .map(|r| {
            (
                format!("wss://{r}.example"),
                "unknown".to_owned(),
                "not_asked".to_owned(),
            )
        })
        .collect();
    want.insert(
        0,
        (
            "wss://b.example".to_owned(),
            "served".to_owned(),
            String::new(),
        ),
    );
    want.insert(
        0,
        (
            "wss://a.example".to_owned(),
            "served".to_owned(),
            String::new(),
        ),
    );
    assert_eq!(words, want);
    // before any session started and before the first sighting: no relay is collected yet
    assert_eq!(presence_of(&db, E1, F1 - 1).await, Vec::<Answer>::new());
    assert_eq!(
        presence(&db, "wss://a.example", E1, F1 - 1).await,
        [answer(
            "wss://a.example",
            "unknown",
            "not_asked",
            None,
            none
        )]
    );

    // the other words and reasons; an alias address answers as its canonical relay
    assert_eq!(
        presence(&db, "ws://b.example", E2, AT).await,
        [answer(
            "wss://b.example",
            "announced",
            "",
            None,
            &sighting("neg", 0, F1 + 20_000)
        )]
    );
    assert_eq!(
        presence(&db, "wss://b.example", E7, AT).await,
        [answer(
            "wss://b.example",
            "served",
            "",
            None,
            &sighting("req", 0, F1 + 7_000)
        )],
        "a sighting on the alias address 3 only"
    );
    assert_eq!(
        presence(&db, "wss://c.example", E4, AT).await,
        [answer(
            "wss://c.example",
            "unknown",
            "restricted_kind",
            None,
            none
        )]
    );
    // E8 shares the first 8 bytes of E1: its own created_at decides, C1 + 1, which sessions 20 and 21 cover
    assert_eq!(
        presence(&db, "wss://c.example", E8, AT).await,
        [answer(
            "wss://c.example",
            "absent",
            "",
            Some(S0 + 4 * HOUR),
            &session(21, "req", C1 - 1_000, C1 + 1_000, "ok", 4)
        )]
    );
    let removed = format!(
        r#"{{"prune":{{"id":1,"what":"months","at_ms":{}}}}}"#,
        i64::from(fixture::PRUNE_DAY) * 86_400_000 + HOUR
    );
    assert_eq!(
        presence(&db, "wss://a.example", E5, AT).await,
        [answer(
            "wss://a.example",
            "unknown",
            "removed",
            None,
            &removed
        )]
    );
    assert_eq!(
        presence(&db, "wss://b.example", E5, AT).await,
        [answer(
            "wss://b.example",
            "served",
            "",
            None,
            &sighting("live", 0, S0 + 10 * HOUR)
        )]
    );
    // before the sighting written after the prune arrived, the marker holds
    assert_eq!(
        presence(&db, "wss://b.example", E5, S0).await,
        [answer(
            "wss://b.example",
            "unknown",
            "removed",
            None,
            &removed
        )]
    );
    // an id the record does not hold, and a relay the registry does not hold: no row
    assert_eq!(
        presence_of(&db, &"0".repeat(64), AT).await,
        Vec::<Answer>::new()
    );
    assert_eq!(
        presence(&db, "wss://nowhere.example", E1, AT).await,
        Vec::<Answer>::new()
    );
}

/// The client of `presence` and `presence_of` is the reader of the test (`TempDb::reader`), with the grants and the
/// profile bb_reader of the user reader: it logs in as that user, and the profile holds its limits
/// (docs/spec/api.md#sql-limits). Its query slots are its own, so a read never fails with code 202 because other tests
/// read at the same time (#1928).
async fn reader_with_its_profile(db: &TempDb) {
    let reader = db.reader().await;
    let got: (String, u64, u64, String) = db
        .clickhouse_as(&reader)
        .query(
            "SELECT currentUser(), toUInt64(getSetting('readonly')), toUInt64(getSetting('max_threads')), \
             toString(getSetting('workload'))",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(got, (reader, 2, 4, "reads_operator".to_owned()));
}

/// A relay of its own, with no sighting and no alias: its canonical relay is itself.
async fn relay(db: &TempDb, id: u32, url: &str) {
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
             ({id}, '{url}', 'clearnet', {id}, fromUnixTimestamp64Milli({S0} - 30 * 86400000), 'listed')"
        ))
        .execute()
        .await
        .unwrap();
}

/// A `neg` or `req` session over the written window WINDOW, asked as `[t_from, t_to - 1]`: the row at open, then
/// the final row with its `missing` and `unserved`, which wins the merge by `ended`. Written twice, as an epoch
/// replayed after a crash writes it, and not merged: the view merges them with FINAL.
async fn session_rows(
    db: &TempDb,
    id: u64,
    relay: u32,
    method: &str,
    ended_h: i64,
    missing: u64,
    unserved: &[String],
) {
    let (t_from, t_to) = WINDOW;
    let filter = format!(r#"{{"since":{t_from},"until":{}}}"#, t_to - 1);
    let list: Vec<String> = unserved.iter().map(|u| format!("unhex('{u}')")).collect();
    let row = |ended: i64, missing: u64, list: &str, status: &str| {
        format!(
            "({id}, {relay}, 'anon', '{method}', '{filter}', {t_from}, {t_to}, fromUnixTimestamp64Milli({S0}), \
             fromUnixTimestamp64Milli({ended}), {missing}, [{list}], '{status}')"
        )
    };
    let sql = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, missing, unserved, \
         status) VALUES {}, {}",
        row(0, 0, "", "open"),
        row(S0 + ended_h * HOUR, missing, &list.join(", "), "ok")
    );
    let ch = db
        .clickhouse()
        .clone()
        .with_setting("optimize_on_insert", "0");
    for _ in 0..2 {
        ch.query_raw(&sql).execute().await.unwrap();
    }
}

/// `n` ids that no relay announced and the record does not hold, each distinct from E1 to E8.
fn other_ids(n: u64) -> Vec<String> {
    (1..=n).map(|i| format!("{i:064x}")).collect()
}

/// The window of the unserved cases: it holds E1 and E7 (created_at C1), E8 (C1 + 1) and E2 (C1 + 20).
const WINDOW: (u64, u64) = (C1 - 1_000, C1 + 1_000);

// Property: an id that the `ok` `neg` session covering its created_at counted unserved is unknown, not_provable, on
// the relay of that session, with that session as its proof, also when another relay served it; every other id of
// the window (E7 in the same second, and E7 and E8 also share the first 4 and 8 bytes of E1) is absent as of the end
// of that session; and a sighting of the id on that relay from a later session makes it served from its first_seen.
// Source of truth: the rule of docs/spec/data.md#presence ("E not one of its unserved ids") and the rows written here.
#[tokio::test]
async fn presence_unserved_not_absent() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    relay(&db, 20, "wss://u.example").await;
    session_rows(&db, 90, 20, "neg", 6, 1, &[E1.to_owned()]).await;
    let proof = session(90, "neg", WINDOW.0, WINDOW.1, "ok", 6);
    let t = S0 + 50 * HOUR;

    assert_eq!(
        presence(&db, "wss://u.example", E1, t).await,
        [answer(
            "wss://u.example",
            "unknown",
            "not_provable",
            None,
            &proof
        )]
    );
    let rows = presence_of(&db, E1, t).await;
    assert_eq!(
        rows.iter()
            .filter(|r| r.1 == "served")
            .map(|r| r.0.as_str())
            .collect::<Vec<_>>(),
        ["wss://a.example", "wss://b.example"],
        "E1 is served by other relays only"
    );
    assert!(rows.contains(&answer(
        "wss://u.example",
        "unknown",
        "not_provable",
        None,
        &proof
    )));
    for other in [E7, E8] {
        assert_eq!(
            presence(&db, "wss://u.example", other, t).await,
            [answer(
                "wss://u.example",
                "absent",
                "",
                Some(S0 + 6 * HOUR),
                &proof
            )],
            "{other}"
        );
    }

    // a later req walk of u returns E1: from its first_seen E1 is served there
    let served = S0 + 100 * HOUR;
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             ({C1}, unhex('{E1}'), 20, 'req', 0, fromUnixTimestamp64Milli({served}), {INS}, 1)"
        ))
        .execute()
        .await
        .unwrap();
    assert_eq!(
        presence(&db, "wss://u.example", E1, served - 1).await,
        [answer(
            "wss://u.example",
            "unknown",
            "not_provable",
            None,
            &proof
        )]
    );
    assert_eq!(
        presence(&db, "wss://u.example", E1, AT).await,
        [answer(
            "wss://u.example",
            "served",
            "",
            None,
            &sighting("req", 0, served)
        )]
    );
}

// Property: unserved is cut at 100 ids, so a `neg` session whose missing is above the length of its unserved list
// proves no absence of any id of its window: with missing 150 or 101 and 100 listed ids, E1 (the last listed) and
// E2, E7 and E8 (not listed) are all not_provable; with missing 100 and the same 100 ids only E1 is. missing of a
// `req` session is no unserved count: it proves absence as before. Source of truth: docs/spec/data.md#presence ("any
// id when its missing is above the length of unserved") and docs/spec/data.md#sessions (unserved of neg only).
#[tokio::test]
async fn presence_unserved_above_100() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    let mut listed = other_ids(99);
    listed.push(E1.to_owned());
    for (id, url, missing) in [
        (21, "wss://v150.example", 150),
        (22, "wss://v101.example", 101),
        (23, "wss://v100.example", 100),
    ] {
        relay(&db, id, url).await;
        session_rows(&db, u64::from(id) + 70, id, "neg", 6, missing, &listed).await;
    }
    relay(&db, 24, "wss://r.example").await;
    session_rows(&db, 94, 24, "req", 6, 5, &[]).await;

    for (id, url) in [(21, "wss://v150.example"), (22, "wss://v101.example")] {
        let proof = session(id + 70, "neg", WINDOW.0, WINDOW.1, "ok", 6);
        for e in [E1, E2, E7, E8] {
            assert_eq!(
                presence(&db, url, e, AT).await,
                [answer(url, "unknown", "not_provable", None, &proof)],
                "{url} {e}"
            );
        }
    }
    let proof = session(93, "neg", WINDOW.0, WINDOW.1, "ok", 6);
    assert_eq!(
        presence(&db, "wss://v100.example", E1, AT).await,
        [answer(
            "wss://v100.example",
            "unknown",
            "not_provable",
            None,
            &proof
        )]
    );
    for e in [E2, E7, E8] {
        assert_eq!(
            presence(&db, "wss://v100.example", e, AT).await,
            [answer(
                "wss://v100.example",
                "absent",
                "",
                Some(S0 + 6 * HOUR),
                &proof
            )],
            "{e}"
        );
    }
    let proof = session(94, "req", WINDOW.0, WINDOW.1, "ok", 6);
    assert_eq!(
        presence(&db, "wss://r.example", E1, AT).await,
        [answer(
            "wss://r.example",
            "absent",
            "",
            Some(S0 + 6 * HOUR),
            &proof
        )]
    );
}

// Property: a later `ok` `neg` session of the same window in which E1 is not unserved proves the absence of E1 from
// its end: before that end E1 is not_provable by the earlier session, after it absent with that end and that session
// as proof; before either session ended no session covers the time. The answers are the same while each session is
// an open row and two final rows not merged (the view merges with FINAL) and after the engine merged them. Source of
// truth: docs/spec/data.md#presence ("a session proves absence at its end") and the rows written here.
#[tokio::test]
async fn presence_unserved_later_session() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    relay(&db, 25, "wss://w.example").await;
    session_rows(&db, 95, 25, "neg", 6, 1, &[E1.to_owned()]).await;
    session_rows(&db, 96, 25, "neg", 8, 0, &[]).await;
    let first = session(95, "neg", WINDOW.0, WINDOW.1, "ok", 6);
    let later = session(96, "neg", WINDOW.0, WINDOW.1, "ok", 8);
    let url = "wss://w.example";
    let want = [
        (5, answer(url, "unknown", "not_asked", None, "{}")),
        (7, answer(url, "unknown", "not_provable", None, &first)),
        (9, answer(url, "absent", "", Some(S0 + 8 * HOUR), &later)),
    ];
    for (h, a) in &want {
        assert_eq!(
            presence(&db, url, E1, S0 + h * HOUR).await,
            std::slice::from_ref(a),
            "hour {h}"
        );
    }

    assert!(
        session_parts(&db).await > 1,
        "the rows are in parts not merged"
    );
    for sql in [
        "SYSTEM START MERGES sessions",
        "OPTIMIZE TABLE sessions FINAL",
    ] {
        db.clickhouse().query_raw(sql).execute().await.unwrap();
    }
    assert_eq!(session_parts(&db).await, 1);
    for (h, a) in &want {
        assert_eq!(
            presence(&db, url, E1, S0 + h * HOUR).await,
            std::slice::from_ref(a),
            "merged, hour {h}"
        );
    }
}

async fn session_parts(db: &TempDb) -> u64 {
    db.clickhouse()
        .query(
            "SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = 'sessions' AND active",
        )
        .fetch_one()
        .await
        .unwrap()
}

// Property: the view reads the kinds of a session note as the closed runs [first, last] that collect writes
// (docs/spec/collect.md#sessions): a kind inside a run of `skipped`, or inside no run of `kept`, makes the session
// unable to prove absence (unknown, not_provable, the session as proof); a kind between runs of `skipped`, or inside a
// run of `kept`, leaves it the proof of absence. Each form has a run of one kind and a run of many, the kind at the
// first and at the last of a run, the top kind 65535 in a run, and an empty `kept` (every kind skipped). Source of
// truth: docs/spec/data.md#presence ("the kind of E not skipped in its filter") and the runs written here by hand for
// E1, kind 1.
#[tokio::test]
async fn presence_reads_kind_runs() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    let cases = [
        (r#""skipped":[[1,1]]"#, false),
        (r#""skipped":[[0,1],[20000,29999]]"#, false),
        (r#""skipped":[[0,0],[2,65535]]"#, true),
        (r#""kept":[[1,1]]"#, true),
        (r#""kept":[[1,3],[7,7]]"#, true),
        (r#""kept":[[0,0],[2,5]]"#, false),
        (r#""kept":[]"#, false),
    ];
    let (t_from, t_to) = WINDOW;
    for (n, (note, proves)) in (30..).zip(cases) {
        let url = format!("wss://n{n}.example");
        relay(&db, n, &url).await;
        let filter = format!(r#"{{"since":{t_from},"until":{},{note}}}"#, t_to - 1);
        db.clickhouse()
            .query_raw(&format!(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
                 VALUES ({n}, {n}, 'anon', 'req', '{filter}', {t_from}, {t_to}, fromUnixTimestamp64Milli({S0}), \
                 fromUnixTimestamp64Milli({}), 'ok')",
                S0 + 6 * HOUR
            ))
            .execute()
            .await
            .unwrap();
        let proof = session(u64::from(n), "req", t_from, t_to, "ok", 6);
        let want = if proves {
            answer(&url, "absent", "", Some(S0 + 6 * HOUR), &proof)
        } else {
            answer(&url, "unknown", "not_provable", None, &proof)
        };
        assert_eq!(presence(&db, &url, E1, AT).await, [want], "{note}");
    }
}

/// The proof of a removal, as the views write it: the `prune_log` row `id`, started at `at` ms.
pub(crate) fn removal(id: u64, what: &str, at: i64) -> String {
    format!(r#"{{"prune":{{"id":{id},"what":"{what}","at_ms":{at}}}}}"#)
}

/// A version of the `prune_log` row `id`, started at `at` ms: `running` at step 2, then `done`, which wins the merge.
async fn prune_row(db: &TempDb, id: u64, at: i64, what: &str, arg: &str, state: &str) {
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO prune_log VALUES ({id}, fromUnixTimestamp64Milli({at}), '{what}', {arg}, ['sightings'], \
             '{state}', if('{state}' = 'done', 3, 2), 1, \
             fromUnixTimestamp64Milli({at} + if('{state}' = 'done', 2, 1)))"
        ))
        .execute()
        .await
        .unwrap();
}

// Property (race): beside a `running` row of a window, a sighting of its start day is `removed`, as the action can
// still delete it, and one of a later insert day is served. Once the row is `done`, each sighting that the record
// still holds was written after the delete, so one of the start day is served too; a relay with none stays `removed`.
// E1, of 2026-11, has a sighting on a of the insert day INS, one on b of the day after, and none on c, whose session
// covered it. Source of truth: docs/spec/data.md#presence (removed data), the fixture and the rows written here.
#[tokio::test]
async fn presence_beside_a_running_prune() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    let at = i64::from(INS) * 86_400_000 + HOUR;
    let relays = ["wss://a.example", "wss://b.example", "wss://c.example"];
    let removed = |relay| answer(relay, "unknown", "removed", None, &removal(2, "keep", at));
    let served = |relay, method, first_seen| {
        answer(relay, "served", "", None, &sighting(method, 0, first_seen))
    };
    let [a, b, c] = relays;
    for (state, on_a) in [("running", removed(a)), ("done", served(a, "live", F1))] {
        prune_row(&db, 2, at, "keep", "'[202611]'", state).await;
        let mut rows = presence_of(&db, E1, AT).await;
        rows.retain(|r| relays.contains(&r.0.as_str()));
        assert_eq!(
            rows,
            [on_a, served(b, "req", F1 + 2_000), removed(c)],
            "{state}"
        );
    }
}

// Property (hostile, restricted): the views find an id at each end of a list of 100,000 ids, and a kind in a list of
// 65,532, as `reader` with its limits; an event whose id and kind the lists lack keeps its answer; and an id parameter
// that is no id, but is a part of the text of `arg`, names no event. Source of truth: the arg shapes of
// docs/spec/data.md#small-record and the lists written here.
#[tokio::test]
async fn presence_reads_large_prune_lists() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    let at = AT - HOUR;
    let c = "wss://c.example";
    let before = presence(&db, c, E2, AT).await;
    let ids = format!(
        "concat('[\"', arrayStringConcat(arrayPushBack(arrayMap(n -> lower(hex(SHA256(toString(n)))), \
         range(99999)), '{E1}'), '\",\"'), '\"]')"
    );
    prune_row(&db, 2, at, "id", &ids, "done").await;
    let kinds = "concat('{\"kinds\":', toString(range(4, 65536)), ',\"before\":202612}')";
    prune_row(&db, 3, at, "kind", kinds, "done").await;

    assert_eq!(
        presence(&db, c, E1, AT).await,
        [answer(c, "unknown", "removed", None, &removal(2, "id", at))]
    );
    assert_eq!(
        presence(&db, c, E4, AT).await,
        [answer(
            c,
            "unknown",
            "removed",
            None,
            &removal(3, "kind", at)
        )]
    );
    assert_eq!(presence(&db, c, E2, AT).await, before);
    let first = "5feceb66ffc86f38d952786c6d696c79c2dbc239dd4e91b46729d73a27fb57e9";
    assert_eq!(
        presence(&db, c, first, AT).await,
        [answer(c, "unknown", "removed", None, &removal(2, "id", at))],
        "SHA-256 of 0, the first id of the list, which the record does not hold"
    );
    for text in ["", "\",\"", &first[..62], &format!("{first}\",\"")] {
        assert_eq!(
            presence_of(&db, text, AT).await,
            Vec::<Answer>::new(),
            "{text}"
        );
    }
}

// Property (hostile): an id that the record does not hold gives no row, also when its first 8 bytes are those of a
// stored event: the id cut by one byte, one byte longer, with another last byte, and the 8 bytes alone. The whole id
// keeps its answer. An event with the same 8 bytes whose body was removed is still found by its own locator row beside
// the stored one, and is `removed` on every relay after the action by kind that removed it. Source of truth:
// docs/spec/data.md#presence, the fixture, and the locator row written here.
#[tokio::test]
async fn presence_of_an_id_with_a_stored_prefix() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    let whole = presence_of(&db, E1, AT).await;
    assert!(whole.len() > 5, "{whole:?}");
    let none = Vec::<Answer>::new();
    let tail = |byte: &str| format!("{}{byte}", &E1[..62]);
    let other = tail(if E1.ends_with("00") { "01" } else { "00" });
    for id in [&E1[..62], &format!("{E1}00"), &other, &E1[..16], ""] {
        assert_eq!(presence_of(&db, id, AT).await, none, "{id:?}");
        assert_eq!(
            presence(&db, "wss://a.example", id, AT).await,
            none,
            "{id:?}"
        );
    }

    let at = AT - HOUR;
    prune_row(&db, 2, at, "kind", "'{\"kinds\":[7777]}'", "done").await;
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO id_index (id8, created_at, kind, pk4) VALUES (unhex('{}'), {C1}, 7777, 'abcd')",
            &E1[..16]
        ))
        .execute()
        .await
        .unwrap();
    let c = "wss://c.example";
    assert_eq!(
        presence(&db, c, &other, AT).await,
        [answer(
            c,
            "unknown",
            "removed",
            None,
            &removal(2, "kind", at)
        )]
    );
    assert_eq!(presence_of(&db, E1, AT).await, whole);
}
