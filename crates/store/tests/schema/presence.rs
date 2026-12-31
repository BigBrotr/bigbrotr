//! The presence rule of v0.3 as the views `bb.presence` and `bb.presence_of` give it (docs/spec/data.md#presence).

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::testkit::TempDb;

use crate::fixture::{self, AT, C1, E1, E2, E4, E5, E7, E8, F1, HOUR, INS, P1, S0};

/// One answer: relay, presence, reason, absent_as_of in ms, proof.
pub(crate) type Answer = (String, String, Option<String>, Option<i64>, String);

pub(crate) async fn presence_of(db: &TempDb, id: &str, at: i64) -> Vec<Answer> {
    db.clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            db,
            &format!(
                "SELECT relay, presence, reason, toUnixTimestamp64Milli(absent_as_of), proof \
                 FROM bb.presence_of(id = '{id}', at = {at}) ORDER BY relay"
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
                "SELECT relay, presence, reason, toUnixTimestamp64Milli(absent_as_of), proof \
                 FROM bb.presence(relay = '{relay}', id = '{id}', at = {at})"
            ),
        ))
        .fetch_all()
        .await
        .unwrap()
}

/// The answer of a row, with `reason` empty for the NULL of a word that has none.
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
        (!reason.is_empty()).then(|| reason.to_owned()),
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

/// The proof of a sighting of this installation.
fn sighting(method: &str, first_seen: i64) -> String {
    format!(
        r#"{{"sighting":{{"method":"{method}","access":"anon","import_id":null,"first_seen_ms":{first_seen}}}}}"#
    )
}

// Property: bb.presence gives each of the four words and each of the five reasons of unknown by the rule of
// docs/spec/data.md#presence: served from a live, req or import sighting, announced from neg sightings only, absent
// from a closed walk over created_at with absent_as_of the start of the latest such session, and unknown with
// not_asked, refused, not_provable (a skipped kind, by skipped or kept; a saturated second; an inconsistent session),
// restricted_kind (kind 4 under an ok session) and removed (a month of a running prune_log row), while a sighting
// written after the prune day is served. Each answer holds at its instant: earlier, the sessions had not ended and
// the sightings had not arrived. Source of truth: the case table below, written from that section and the fixture.
#[tokio::test]
async fn presence_view_cases() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    fixture::again(&db).await;
    let none = "{}";
    reader_with_its_profile(&db).await;

    assert_eq!(
        presence_of(&db, E1, AT).await,
        [
            answer("wss://a.example", "served", "", None, &sighting("live", F1)),
            answer(
                "wss://b.example",
                "served",
                "",
                None,
                &sighting("req", F1 + 2_000)
            ),
            answer(
                "wss://c.example",
                "absent",
                "",
                Some(S0),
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
    let words: Vec<(String, String, Option<String>)> = presence_of(&db, E1, early)
        .await
        .into_iter()
        .map(|(r, p, x, _, _)| (r, p, x))
        .collect();
    let mut want: Vec<(String, String, Option<String>)> = ["c", "d", "e", "f", "g", "h", "i", "k"]
        .iter()
        .map(|r| {
            (
                format!("wss://{r}.example"),
                "unknown".to_owned(),
                Some("not_asked".to_owned()),
            )
        })
        .collect();
    want.insert(0, ("wss://b.example".to_owned(), "served".to_owned(), None));
    want.insert(0, ("wss://a.example".to_owned(), "served".to_owned(), None));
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
            &sighting("neg", F1 + 20_000)
        )]
    );
    assert_eq!(
        presence(&db, "wss://b.example", E7, AT).await,
        [answer(
            "wss://b.example",
            "served",
            "",
            None,
            &sighting("req", F1 + 7_000)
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
            Some(S0),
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
            &sighting("live", S0 + 10 * HOUR)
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

// Property (#2655): an absence is as old as the lists that prove it. A NIP-77 session that ran from hour 5 to hour 6 and
// goes on with the lists of one that began at hour 1 proves what was there then, and a walk that began at hour 2 is the
// newer proof, though it ended before. Source of truth: docs/spec/data.md#presence, the hours written here.
#[tokio::test]
async fn an_absence_is_as_old_as_its_lists() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    let relay = "wss://h.example";
    let add = |id: u64, method: &'static str, (started, ended): (i64, i64), filter: String| {
        let sql = format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT {id}, id, 'anon', '{method}', '{filter}', {C1} - 100, {C1} + 100, \
               fromUnixTimestamp64Milli({}), fromUnixTimestamp64Milli({}), 'ok' FROM relays WHERE url = '{relay}'",
            S0 + started * HOUR,
            S0 + ended * HOUR
        );
        let db = &db;
        async move { db.clickhouse().query(&sql).execute().await.unwrap() }
    };
    let asked = format!(r#""since":{},"until":{}"#, C1 - 100, C1 + 99);
    let lists = format!(r#"{{{asked},"lists_ms":{}}}"#, S0 + HOUR);
    add(901, "neg", (5, 6), lists).await;
    let of = |hour, id, method, ended| {
        let proof = session(id, method, C1 - 100, C1 + 100, "ok", ended);
        [answer(relay, "absent", "", Some(S0 + hour * HOUR), &proof)]
    };
    assert_eq!(presence(&db, relay, E1, AT).await, of(1, 901, "neg", 6));
    add(902, "req", (2, 3), format!("{{{asked}}}")).await;
    assert_eq!(presence(&db, relay, E1, AT).await, of(2, 902, "req", 3));
}

// Property: a sighting behind AUTH answers `served` or `announced`, and its proof says `access: auth`, only while no
// reader without a key got the event from that relay: relay h gives E1 behind AUTH alone; relay a gave it so 1 h before
// its anonymous live copy, and the proof stays that copy. Source of truth: docs/spec/data.md#presence and the sightings
// written here.
#[tokio::test]
async fn a_proof_behind_auth_is_the_last_one() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    let early = F1 - HOUR;
    for (relay, method) in [
        ("wss://a.example", "live_auth"),
        ("wss://h.example", "req_auth"),
    ] {
        db.clickhouse()
            .query(&format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT DISTINCT created_at, id, (SELECT id FROM relays WHERE url = '{relay}'), '{method}', 0, \
                   fromUnixTimestamp64Milli({early}), ins, kind FROM sightings WHERE id = unhex('{E1}') LIMIT 1"
            ))
            .execute()
            .await
            .unwrap();
    }
    let auth = sighting("req", early).replace("anon", "auth");
    for (relay, proof) in [
        ("wss://a.example", sighting("live", F1)),
        ("wss://h.example", auth),
    ] {
        assert_eq!(
            presence(&db, relay, E1, AT).await,
            [answer(relay, "served", "", None, &proof)]
        );
    }
}

/// The client of `presence` and `presence_of` is the reader of the test (`TempDb::reader`), with the grants and the
/// profile bb_reader of the user reader: it logs in as that user, and the profile holds its limits
/// (docs/spec/api.md#sql-limits). Its query slots are its own, so a read never fails with code 202 because other tests
/// read at the same time.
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

/// Relays of their own, `(id, url)`, with no sighting and no alias: each is its own canonical relay.
async fn write_relays(db: &TempDb, relays: &[(u32, String)]) {
    let rows: Vec<String> = relays
        .iter()
        .map(|(id, url)| {
            format!(
                "({id}, '{url}', 'clearnet', {id}, fromUnixTimestamp64Milli({S0} - 30 * 86400000), 'listed')"
            )
        })
        .collect();
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .unwrap();
}

/// The rows of a `neg` or `req` session over the written window WINDOW, asked as `[t_from, t_to - 1]`: the row at open,
/// then the final row with its `missing` and `unserved`, which wins the merge by `ended`.
fn session_rows(
    id: u64,
    relay: u32,
    method: &str,
    ended_h: i64,
    missing: u64,
    unserved: &[String],
) -> String {
    let (t_from, t_to) = WINDOW;
    let filter = format!(r#"{{"since":{t_from},"until":{}}}"#, t_to - 1);
    let list: Vec<String> = unserved.iter().map(|u| format!("unhex('{u}')")).collect();
    let row = |ended: i64, missing: u64, list: &str, status: &str| {
        format!(
            "({id}, {relay}, 'anon', '{method}', '{filter}', {t_from}, {t_to}, fromUnixTimestamp64Milli({S0}), \
             fromUnixTimestamp64Milli({ended}), {missing}, [{list}], '{status}')"
        )
    };
    format!(
        "{}, {}",
        row(0, 0, "", "open"),
        row(S0 + ended_h * HOUR, missing, &list.join(", "), "ok")
    )
}

/// Writes the `session_rows` twice, as an epoch replayed after a crash writes them, and not merged: the view merges
/// them with FINAL.
async fn write_sessions(db: &TempDb, rows: &[String]) {
    let sql = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, missing, unserved, \
         status) VALUES {}",
        rows.join(", ")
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

/// One case of `presence_by_session_and_prune`: the answer of the relay `want.0` for the event `id` at `at`.
struct Case {
    name: String,
    id: &'static str,
    at: i64,
    want: Answer,
}

fn case(name: impl std::fmt::Display, id: &'static str, at: i64, want: Answer) -> Case {
    Case {
        name: name.to_string(),
        id,
        at,
        want,
    }
}

/// Judges each case by the row of its relay in one read of `bb.presence_of` for its event and instant, which gives
/// every relay; and by `bb.presence` for the relay of the first case of each read. Returns the reads.
async fn judge(
    db: &TempDb,
    t: &mut Cases,
    cases: &[Case],
) -> BTreeMap<(&'static str, i64), Vec<Answer>> {
    let mut reads = BTreeMap::new();
    for c in cases {
        let (relay, hours) = (&c.want.0, (c.at - S0) / HOUR);
        t.case(format!(
            "{}: {} on {relay} at {hours} h",
            c.name,
            &c.id[..18]
        ));
        let key = (c.id, c.at);
        if let Entry::Vacant(read) = reads.entry(key) {
            read.insert(presence_of(db, c.id, c.at).await);
            t.eq(presence(db, relay, c.id, c.at).await, [c.want.clone()]);
        }
        let got: Vec<&Answer> = reads[&key].iter().filter(|r| r.0 == *relay).collect();
        t.eq(got, [&c.want]);
    }
    reads
}

/// An event of the second C1, of `unserved_not_absent` alone: its id ends with a zero byte.
const E_ZERO: &str = "ececececececececececececececececececececececececececececececec00";

/// The instant at which a sighting of E1 on the relay u arrives.
const SERVED: i64 = S0 + 100 * HOUR;

/// An id that the `ok` `neg` session covering its created_at counted unserved is unknown, not_provable, on the relay
/// of that session, with that session as its proof, also when another relay served it or it ends with a zero byte; every other id of the window
/// (E7 in the same second, and E7 and E8 also share the first 4 and 8 bytes of E1) is absent as of the start of that
/// session; and a sighting of the id on that relay from a later session makes it served from its first_seen. Source of
/// truth: the rule of docs/spec/data.md#presence ("E not one of its unserved ids") and the rows written here.
async fn unserved_not_absent(db: &TempDb) -> Vec<Case> {
    let url = "wss://u.example";
    write_relays(db, &[(20, url.to_owned())]).await;
    let listed = [E1, E_ZERO].map(str::to_owned);
    write_sessions(db, &[session_rows(90, 20, "neg", 6, 2, &listed)]).await;
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
             (1, unhex('{P1}'), {C1}, unhex('{E_ZERO}'), '', [], '', 0, 'full', {INS})"
        ),
        format!(
            "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
             WHERE id = unhex('{E_ZERO}')"
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    // a later req walk of u returns E1
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             ({C1}, unhex('{E1}'), 20, 'req', 0, fromUnixTimestamp64Milli({SERVED}), {INS}, 1)"
        ))
        .execute()
        .await
        .unwrap();
    let proof = session(90, "neg", WINDOW.0, WINDOW.1, "ok", 6);
    let unserved = answer(url, "unknown", "not_provable", None, &proof);
    let absent = answer(url, "absent", "", Some(S0), &proof);
    let served = answer(url, "served", "", None, &sighting("req", SERVED));
    vec![
        case("unserved, not served yet", E1, SERVED - 1, unserved.clone()),
        case(
            "unserved, with a zero byte at its end",
            E_ZERO,
            AT,
            unserved,
        ),
        case("unserved, then served", E1, AT, served),
        case("not the unserved id", E7, AT, absent.clone()),
        case("not the unserved id", E8, AT, absent),
    ]
}

/// unserved is cut at 100 ids, so a `neg` session whose missing is above the length of its unserved list proves no
/// absence of any id of its window: with missing 150 or 101 and 100 listed ids, E1 (the last listed) and E2, E7 and E8
/// (not listed) are all not_provable; with missing 100 and the same 100 ids only E1 is. missing of a `req` session is
/// no unserved count: it proves absence as before. Source of truth: docs/spec/data.md#presence ("any id when its
/// missing is above the length of unserved") and docs/spec/data.md#sessions (unserved of neg only).
async fn unserved_above_100(db: &TempDb) -> Vec<Case> {
    let mut listed = other_ids(99);
    listed.push(E1.to_owned());
    let (mut relays, mut rows, mut cases) = (Vec::new(), Vec::new(), Vec::new());
    for (id, missing) in [(21, 150), (22, 101), (23, 100)] {
        let url = format!("wss://v{missing}.example");
        relays.push((id, url.clone()));
        rows.push(session_rows(
            u64::from(id) + 70,
            id,
            "neg",
            6,
            missing,
            &listed,
        ));
        let proof = session(u64::from(id) + 70, "neg", WINDOW.0, WINDOW.1, "ok", 6);
        for e in [E1, E2, E7, E8] {
            let want = if missing > 100 || e == E1 {
                answer(&url, "unknown", "not_provable", None, &proof)
            } else {
                answer(&url, "absent", "", Some(S0), &proof)
            };
            cases.push(case(format!("missing {missing}, 100 listed"), e, AT, want));
        }
    }
    let url = "wss://r.example";
    relays.push((24, url.to_owned()));
    rows.push(session_rows(94, 24, "req", 6, 5, &[]));
    write_relays(db, &relays).await;
    write_sessions(db, &rows).await;
    let proof = session(94, "req", WINDOW.0, WINDOW.1, "ok", 6);
    let want = answer(url, "absent", "", Some(S0), &proof);
    cases.push(case("missing of a req session", E1, AT, want));
    cases
}

/// A later `ok` `neg` session of the same window in which E1 is not unserved proves the absence of E1 from its end:
/// before that end E1 is not_provable by the earlier session, after it absent with its start and that session as proof;
/// before either session ended no session covers the time. Source of truth: docs/spec/data.md#presence (a
/// session that ended at or before T; "the start of the session that proves it") and the rows written here.
async fn unserved_later_session(db: &TempDb) -> Vec<Case> {
    let url = "wss://w.example";
    write_relays(db, &[(25, url.to_owned())]).await;
    let rows = [
        session_rows(95, 25, "neg", 6, 1, &[E1.to_owned()]),
        session_rows(96, 25, "neg", 8, 0, &[]),
    ];
    write_sessions(db, &rows).await;
    let first = session(95, "neg", WINDOW.0, WINDOW.1, "ok", 6);
    let later = session(96, "neg", WINDOW.0, WINDOW.1, "ok", 8);
    vec![
        case(
            "before either session ended",
            E1,
            S0 + 5 * HOUR,
            answer(url, "unknown", "not_asked", None, "{}"),
        ),
        case(
            "between the ends of two sessions",
            E1,
            S0 + 7 * HOUR,
            answer(url, "unknown", "not_provable", None, &first),
        ),
        case(
            "after the later session",
            E1,
            S0 + 9 * HOUR,
            answer(url, "absent", "", Some(S0), &later),
        ),
    ]
}

/// The view reads the kinds of a session note as the closed runs [first, last] that collect writes
/// (docs/spec/collect.md#sessions): a kind inside a run of `skipped`, or inside no run of `kept`, makes the session
/// unable to prove absence (unknown, not_provable, the session as proof); a kind between runs of `skipped`, or inside a
/// run of `kept`, leaves it the proof of absence. Each form has a run of one kind and a run of many, the kind at the
/// first and at the last of a run, the top kind 65535 in a run, and an empty `kept` (every kind skipped). Source of
/// truth: docs/spec/data.md#presence ("the kind of E not skipped in its filter") and the runs written here by hand for
/// E1, kind 1.
async fn kind_runs(db: &TempDb) -> Vec<Case> {
    let notes = [
        (r#""skipped":[[1,1]]"#, false),
        (r#""skipped":[[0,1],[20000,29999]]"#, false),
        (r#""skipped":[[0,0],[2,65535]]"#, true),
        (r#""kept":[[1,1]]"#, true),
        (r#""kept":[[1,3],[7,7]]"#, true),
        (r#""kept":[[0,0],[2,5]]"#, false),
        (r#""kept":[]"#, false),
    ];
    let (t_from, t_to) = WINDOW;
    let (mut relays, mut rows, mut cases) = (Vec::new(), Vec::new(), Vec::new());
    for (n, (note, proves)) in (30..).zip(notes) {
        let url = format!("wss://n{n}.example");
        relays.push((n, url.clone()));
        rows.push(format!(
            "({n}, {n}, 'anon', 'req', '{{\"since\":{t_from},\"until\":{},{note}}}', {t_from}, {t_to}, \
             fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({}), 'ok')",
            t_to - 1,
            S0 + 6 * HOUR
        ));
        let proof = session(u64::from(n), "req", t_from, t_to, "ok", 6);
        let want = if proves {
            answer(&url, "absent", "", Some(S0), &proof)
        } else {
            answer(&url, "unknown", "not_provable", None, &proof)
        };
        cases.push(case(note, E1, AT, want));
    }
    write_relays(db, &relays).await;
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .unwrap();
    cases
}

/// A session that asked the present state of people below `since` says nothing of an event of another kind: E1, kind 1, is
/// `not_asked` beside one that ended `ok` and beside one that the relay refused, as if there were none. Of a kind that it
/// asked it is a session as any other: `ok` proves the absence, `inconsistent` proves nothing and `refused_age` is
/// `refused`. Source of truth: docs/spec/data.md#silence ("the kind"), docs/spec/collect.md#present-state and the rows
/// written here.
async fn present_state(db: &TempDb) -> Vec<Case> {
    let others = r#""kept":[[0,0],[3,3],[62,62],[10002,10002]],"present":true"#;
    let its_own = r#""kept":[[0,1]],"present":true"#;
    let (t_from, t_to) = WINDOW;
    let (mut relays, mut rows, mut cases) = (Vec::new(), Vec::new(), Vec::new());
    for (n, (note, status, presence, reason)) in (60..).zip([
        (others, "ok", "unknown", "not_asked"),
        (others, "refused_age", "unknown", "not_asked"),
        (its_own, "ok", "absent", ""),
        (its_own, "inconsistent", "unknown", "not_provable"),
        (its_own, "refused_age", "unknown", "refused"),
    ]) {
        let url = format!("wss://n{n}.example");
        relays.push((n, url.clone()));
        // one that ended `ok` covers what it asked, any other nothing
        let from = if status == "ok" { t_from } else { t_to };
        rows.push(format!(
            "({n}, {n}, 'anon', 'req', '{{\"since\":{t_from},\"until\":{},{note}}}', {from}, {t_to}, \
             fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({}), '{status}')",
            t_to - 1,
            S0 + 6 * HOUR
        ));
        let proof = match reason {
            "not_asked" => "{}".to_owned(),
            _ => session(u64::from(n), "req", from, t_to, status, 6),
        };
        let as_of = (presence == "absent").then_some(S0);
        let want = answer(&url, presence, reason, as_of, &proof);
        cases.push(case(format!("{status}, {note}"), E1, AT, want));
    }
    write_relays(db, &relays).await;
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .unwrap();
    cases
}

/// A live session proves no absence, so an event of a kind outside its list is unknown (`not_asked`), never absent, and
/// so is one of a kind in it: the relays had E1, kind 1, or not, before or after the session. The recovery of the live
/// socket names the list too and claims no window. Source of truth: docs/spec/collect.md#live-filter and
/// docs/spec/data.md#presence (only a `req` or `neg` session proves absence).
async fn listed_live(db: &TempDb) -> Vec<Case> {
    let lists = [("list-without-1", "[0,3]"), ("list-with-1", "[0,1,3]")];
    let (_, t_to) = WINDOW;
    let (mut relays, mut rows, mut cases) = (Vec::new(), Vec::new(), Vec::new());
    for (n, (list, _)) in (40..).zip(lists) {
        let url = format!("wss://n{n}.example");
        relays.push((n, url.clone()));
        for (id, method, asked, to) in [
            (n, "live", "\"limit\":0".to_owned(), 0),
            (
                n + 10,
                "req",
                format!("\"since\":0,\"until\":{t_to}"),
                t_to + 1,
            ),
        ] {
            let status = if method == "live" {
                "ok"
            } else {
                "interrupted"
            };
            rows.push(format!(
                "({id}, {n}, 'anon', '{method}', '{{{asked},\"listed\":\"{list}\",\"skipped\":[[20000,29999]]}}', {to}, \
                 {to}, fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({}), '{status}')",
                S0 + 6 * HOUR
            ));
        }
        cases.push(case(
            list,
            E1,
            AT,
            answer(&url, "unknown", "not_asked", None, "{}"),
        ));
    }
    write_relays(db, &relays).await;
    let lists: Vec<String> = lists.iter().map(|(n, k)| format!("('{n}', {k})")).collect();
    for sql in [
        format!("INSERT INTO kind_lists VALUES {}", lists.join(", ")),
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES {}",
            rows.join(", ")
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    cases
}

/// Beside a `running` row of a window, a sighting of its start day is `removed`, as the action can still delete it, and
/// one of a later insert day is served. Once the row is `done`, each sighting that the record still holds was written
/// after the delete, so one of the start day is served too; a relay with none stays `removed`. E1, of 2026-11, has a
/// sighting on a of the insert day INS, one on b of the day after, and none on c, whose session covered it. Source of
/// truth: docs/spec/data.md#presence (removed data), the fixture and the rows written here.
async fn beside_a_prune(db: &TempDb, state: &str) -> Vec<Case> {
    let at = i64::from(INS) * 86_400_000 + HOUR;
    prune_row(db, 2, at, "keep", "'[202611]'", state).await;
    let removed = |relay| answer(relay, "unknown", "removed", None, &removal(2, "keep", at));
    let served = |relay, method, first_seen| {
        answer(relay, "served", "", None, &sighting(method, first_seen))
    };
    let a = "wss://a.example";
    let on_a = if state == "done" {
        served(a, "live", F1)
    } else {
        removed(a)
    };
    [
        on_a,
        served("wss://b.example", "req", F1 + 2_000),
        removed("wss://c.example"),
    ]
    .into_iter()
    .map(|want| case(format!("prune {state}"), E1, AT, want))
    .collect()
}

// Property: what a session note, an unserved list and a prune make of the answer of a relay: `unserved_not_absent`,
// `unserved_above_100`, `unserved_later_session`, `kind_runs`, `present_state`, `listed_live` and `beside_a_prune` say it,
// each with its source of truth, for relays of its own in one fixture. The answers of the three unserved groups hold while each session is an
// open row and two final rows not merged (the view merges with FINAL), and those of `unserved_later_session` also after
// the engine merged them. The prune is last: it removes the month of E1 on every relay.
#[tokio::test]
async fn presence_by_session_and_prune() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    let mut t = Cases::default();

    let later = unserved_later_session(&db).await;
    let mut cases = unserved_not_absent(&db).await;
    cases.extend(unserved_above_100(&db).await);
    cases.extend(kind_runs(&db).await);
    cases.extend(present_state(&db).await);
    cases.extend(listed_live(&db).await);
    assert!(
        session_parts(&db).await > 1,
        "the rows are in parts not merged"
    );
    judge(&db, &mut t, &later).await;
    let reads = judge(&db, &mut t, &cases).await;
    t.case("E1 is served by other relays only, before its sighting on u");
    let served: Vec<&str> = reads[&(E1, SERVED - 1)]
        .iter()
        .filter(|r| r.1 == "served")
        .map(|r| r.0.as_str())
        .collect();
    t.eq(served, ["wss://a.example", "wss://b.example"]);

    for sql in [
        "SYSTEM START MERGES sessions",
        "OPTIMIZE TABLE sessions FINAL",
    ] {
        db.clickhouse().query_raw(sql).execute().await.unwrap();
    }
    assert_eq!(session_parts(&db).await, 1);
    let merged: Vec<Case> = later
        .into_iter()
        .map(|c| case(format!("{}, merged", c.name), c.id, c.at, c.want))
        .collect();
    judge(&db, &mut t, &merged).await;

    for state in ["running", "done"] {
        let cases = beside_a_prune(&db, state).await;
        judge(&db, &mut t, &cases).await;
    }
    // A later removal of the author that found nothing, so names no table, took none of these away.
    let nothing = format!(
        "INSERT INTO prune_log VALUES (3, fromUnixTimestamp64Milli({AT}), 'author', '\"{P1}\"', [], 'done', 3, 0, now64(3))"
    );
    db.clickhouse().query_raw(&nothing).execute().await.unwrap();
    let cases = beside_a_prune(&db, "done").await;
    judge(&db, &mut t, &cases).await;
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

// presence::level_removes_nothing. Property: a row of `prune_log` that lowered a level, of a kind or of the marked
// events, running or done, changes no answer: a lowered event keeps its sightings. Source of truth:
// docs/spec/data.md#presence, and the answers before the rows.
#[tokio::test]
async fn level_removes_nothing() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    let answers = async || {
        let mut all = Vec::new();
        for id in [E1, E2, E4] {
            all.push(presence_of(&db, id, AT).await);
        }
        all
    };
    let before = answers().await;
    assert!(before.iter().all(|of| of.len() > 1), "{before:?}");
    let at = AT - HOUR;
    let args = [
        "'{\"marked\":true,\"to\":\"meta\"}'",
        "concat('{\"kinds\":', toString(range(0, 65536)), ',\"to\":\"lean\"}')",
    ];
    for state in ["running", "done"] {
        for (id, arg) in (2..).zip(args) {
            prune_row(&db, id, at, "level", arg, state).await;
        }
        assert_eq!(answers().await, before, "{state}");
    }
}

// Property (hostile, restricted): the views find an id at each end of a list of 100,000 ids, and a kind in a list of
// 65,532, as `reader` with its limits; an event whose id and kind the lists lack keeps its answer; and an id parameter
// that is no id, but is a part of the text of `arg`, names no event. Source of truth: the arg shapes of
// docs/spec/data.md#small-record and the lists written here.
#[tokio::test]
async fn presence_reads_large_prune_lists() {
    let db = TempDb::with_views().await;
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

// Property: the rows that a presence read takes do not grow with the checks: after 500,000 more connection rows of
// collect on the relays of the record, the answer is the same and the read takes less than a tenth of them. Source of
// truth: `read_rows` of ClickHouse's own `system.query_log`, and the answer before the rows.
#[tokio::test]
async fn presence_reads_no_check_rows() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    let before = presence_of(&db, E1, AT).await;
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) \
             SELECT 'open', 11, 11, fromUnixTimestamp64Milli({S0} + number), 0, 1, 128, 'fail' FROM numbers(500000)"
        ))
        .execute()
        .await
        .unwrap();
    assert_eq!(presence_of(&db, E1, AT).await, before);
    let read: Vec<u64> = db
        .query_log(
            "SELECT read_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query LIKE 'SELECT relay, presence, reason, %presence_of(%' ORDER BY event_time_microseconds",
            2,
        )
        .await;
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(read[1] < 50_000, "{read:?}");
}

// Property: the cause of a removal is read by the whole `d` tag of the event, an empty one and one that is longer than
// what a statement holds of it: the version and the request of the same signer whose tag starts with the same 200 bytes
// count for nothing, the ones of its own tag do. The read takes a small part of the 300,000 other addresses of the
// signer, as of a key that signs NIP-85 assertions. Source of truth: docs/spec/data.md#current-state, the rows written
// here, and `read_rows` of ClickHouse's own `system.query_log`.
#[tokio::test]
async fn an_address_is_found_by_its_tag() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    let run = async |sql: String| {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    };
    let (created_at, kind) = (C1 + 40, 30_382);
    let others = "lower(hex(SHA256(toString(number))))";
    run(format!(
        "INSERT INTO current SELECT {kind}, unhex('{P1}'), {others}, ({created_at}, unhex(repeat('00', 32))), 1 \
         FROM numbers(300000)"
    ))
    .await;
    run(format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) \
         SELECT 'a', concat('{kind}:{P1}:', {others}), unhex('{P1}'), '', {created_at} FROM numbers(300000)"
    ))
    .await;
    let long = "k".repeat(200);
    let mut asked = 0;
    for (id, own, other) in [
        ("d7".repeat(32), format!("{long}1"), format!("{long}2")),
        ("d8".repeat(32), String::new(), "1".to_owned()),
    ] {
        for sql in [
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
                 ({kind}, unhex('{P1}'), {created_at}, unhex('{id}'), unhex(repeat('{id}', 2)), [['d', '{own}']], '', 1, 'full', {INS})"
            ),
            format!(
                "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
                 WHERE id = unhex('{id}')"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
                 ({created_at}, unhex('{id}'), 1, 'live', 0, fromUnixTimestamp64Milli({F1}), {INS}, {kind})"
            ),
            format!(
                "INSERT INTO transitions (created_at, id, relay, at, state, session) VALUES \
                 ({created_at}, unhex('{id}'), 1, fromUnixTimestamp64Milli({S0} + {HOUR}), 'gone', 9)"
            ),
        ] {
            run(sql).await;
        }
        let version = |d: &str| {
            format!(
                "INSERT INTO current VALUES ({kind}, unhex('{P1}'), '{d}', ({created_at} + 5, unhex(repeat('00', 32))), 2)"
            )
        };
        let request = |d: &str| {
            format!(
                "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES \
                 ('a', '{kind}:{P1}:{d}', unhex('{P1}'), '', {created_at} + 5)"
            )
        };
        for (row, cause) in [
            (version(&other), "unexplained"),
            (request(&other), "unexplained"),
            (request(&own), "deleted"),
            (version(&own), "superseded"),
        ] {
            run(row).await;
            let said = presence(&db, "wss://a.example", &id, AT).await;
            assert_eq!((said.len(), said[0].1.as_str()), (1, "absent"), "{said:?}");
            assert!(
                said[0].4.contains(&format!("\"cause\":\"{cause}\"")),
                "{cause}: {said:?}"
            );
            asked += 1;
        }
    }
    let read: Vec<u64> = db
        .query_log(
            "SELECT read_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query LIKE 'SELECT relay, presence, reason, %presence(%' ORDER BY event_time_microseconds",
            asked,
        )
        .await;
    assert_eq!(read.len(), asked, "{read:?}");
    assert!(read.iter().all(|rows| *rows < 150_000), "{read:?}");
}

// Property (hostile): an id that the record does not hold gives no row, also when its first 8 bytes are those of a
// stored event: the id cut by one byte, one byte longer, with another last byte, and the 8 bytes alone. The whole id
// keeps its answer. An event with the same 8 bytes whose body was removed is still found by its own locator row beside
// the stored one, and is `removed` on every relay after the action by kind that removed it. Source of truth:
// docs/spec/data.md#presence, the fixture, and the locator row written here.
#[tokio::test]
async fn presence_of_an_id_with_a_stored_prefix() {
    let db = TempDb::with_views().await;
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

// presence::replaced_version_is_unknown. Property: an `ok` session that covered an old version of a replaceable or
// addressable event, with no sighting of it on that relay, leaves it `unknown`, `not_provable`, with that session as
// its proof; the newest version is `absent` by the same session; an old version with a sighting is `served`; and a horizon
// above both says `absent` of the newest one alone. A newer version counts from the day it came: `current` knows that of
// the kind 10002 and not yet that of the kind 30023. A version of another `d` tag, and one dated 3 days after it came,
// replace nothing. Source of truth: docs/spec/data.md#silence and the rows written here.
#[tokio::test]
async fn replaced_version_is_unknown() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    let (url, holder, cut) = ("wss://v.example", "wss://w.example", "wss://x.example");
    let relays = [(20, url), (21, holder), (22, cut)];
    write_relays(&db, &relays.map(|(id, url)| (id, url.to_owned()))).await;
    let rows: Vec<String> = (relays.iter().zip(95_u64..))
        .map(|((relay, _), id)| session_rows(id, *relay, "req", 6, 0, &[]))
        .collect();
    write_sessions(&db, &rows).await;
    let future = (u64::from(INS) + 4) * 86_400 - C1;
    // Kind, seconds after C1, first byte pair of the id, `d` tag, insert day.
    let versions = [
        (10_002, 1, "91", "", INS),
        (10_002, 2, "92", "", INS),
        (30_023, 1, "93", "x", INS),
        (30_023, 2, "94", "x", INS + 1),
        (30_023, 1, "95", "y", INS),
        (30_023, 1, "96", "z", INS),
        // Dated 3 days after the day it came.
        (30_023, future, "97", "z", INS + 1),
    ];
    for (kind, after, id, d, ins) in versions {
        let (id, at) = (id.repeat(32), C1 + after);
        let tags = if d.is_empty() {
            String::new()
        } else {
            format!("['d', '{d}']")
        };
        for sql in [
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
                 ({kind}, unhex('{P1}'), {at}, unhex('{id}'), '', [{tags}], '', 0, 'full', {ins})"
            ),
            format!(
                "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
                 WHERE id = unhex('{id}')"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
                 ({at}, unhex('{id}'), 21, 'req', 0, fromUnixTimestamp64Milli({F1}), {ins}, {kind})"
            ),
        ] {
            db.clickhouse().query_raw(&sql).execute().await.unwrap();
        }
    }
    for sql in [
        format!(
            "INSERT INTO current SELECT kind, pubkey, if(kind = 10002, '', tags[1][2]) AS d, \
             max((created_at, bitNot(id))), count() FROM events \
             WHERE kind IN (10002, 30023) AND ins = {INS} GROUP BY kind, pubkey, d"
        ),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, state, updated) VALUES ('current', {INS}, 'ok', now64(3))"
        ),
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES \
             (22, fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 97, 'anon', {}, {} + 100, 5)",
            WINDOW.0, C1
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let proof = session(95, "req", WINDOW.0, WINDOW.1, "ok", 6);
    let unknown = answer(url, "unknown", "not_provable", None, &proof);
    let absent = answer(url, "absent", "", Some(S0), &proof);
    for (id, name, want) in [
        ("91", "an old version, by `current`", &unknown),
        ("92", "the newest one", &absent),
        (
            "93",
            "an old version, by the events after `current`",
            &unknown,
        ),
        ("94", "the newest one, of the day after", &absent),
        ("95", "another address", &absent),
        ("96", "beside a version of the future", &absent),
    ] {
        let id = id.repeat(32);
        let said = presence_of(&db, &id, AT).await;
        let of = |relay: &str| said.iter().filter(|a| a.0 == relay).collect::<Vec<_>>();
        assert_eq!(of(url), [want], "{name}");
        let one = presence(&db, url, &id, AT).await;
        assert_eq!(one, std::slice::from_ref(want), "{name}");
        assert_eq!(
            of(holder),
            [&answer(holder, "served", "", None, &sighting("req", F1))],
            "{name}"
        );
        assert_eq!(of(cut)[0].1, want.1, "{name}: below a horizon");
    }
}

// Property: a horizon says nothing of an event of a kind that its audit did not ask for, nor of one that this audit named
// and did not get, nor of an old version, all of which the relay can hold: as the silence of the same session. Source of
// truth: docs/spec/data.md#silence and the rows written here.
#[tokio::test]
async fn a_horizon_keeps_the_rule() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    let holder = "wss://w.example";
    let mut said = Vec::new();
    let relays = [
        "wss://kept.example",
        "wss://named.example",
        "wss://plain.example",
    ];
    let all: Vec<(u32, String)> = [holder]
        .iter()
        .chain(&relays)
        .zip(20_u32..)
        .map(|(u, i)| (i, (*u).to_owned()))
        .collect();
    write_relays(&db, &all).await;
    let id = "a1".repeat(32);
    let at = C1 + 1;
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
             (7, unhex('{P1}'), {at}, unhex('{id}'), '', [], '', 0, 'full', {INS})"
        ),
        format!(
            "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
             WHERE id = unhex('{id}')"
        ),
        // the holder, and the relay whose audit did not ask kind 7, gave it before
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             ({at}, unhex('{id}'), 20, 'req', 0, fromUnixTimestamp64Milli({F1}), {INS}, 7), \
             ({at}, unhex('{id}'), 21, 'req', 0, fromUnixTimestamp64Milli({F1}), {INS}, 7)"
        ),
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, missing, unserved, status, compared) VALUES \
             (96, 21, 'anon', 'neg', '{{\"kinds\":[1],\"kept\":[[1,1]],\"revisit\":true,\"audit\":true}}', {0}, {1}, \
              fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 0, [], 'ok', 5), \
             (97, 22, 'anon', 'neg', '{{\"since\":{0},\"until\":{2},\"revisit\":true,\"audit\":true}}', {0}, {1}, \
              fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 1, [unhex('{id}')], 'ok', 5), \
             (98, 23, 'anon', 'neg', '{{\"revisit\":true,\"audit\":true}}', {0}, {1}, \
              fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 0, [], 'ok', 5)",
            WINDOW.0,
            WINDOW.1,
            WINDOW.1 - 1
        ),
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES \
             (21, fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 96, 'anon', {0}, {C1} + 100, 5), \
             (22, fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 97, 'anon', {0}, {C1} + 100, 5), \
             (23, fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 98, 'anon', {0}, {C1} + 100, 5)",
            WINDOW.0
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    for url in relays {
        let one = presence(&db, url, &id, AT).await;
        said.push((one[0].1.clone(), one[0].2.clone()));
    }
    let word = |w: &str, r: Option<&str>| (w.to_owned(), r.map(str::to_owned));
    assert_eq!(
        said,
        [
            word("served", None),
            word("unknown", Some("not_provable")),
            word("absent", None)
        ]
    );
}

// Property: the horizon of one kind says nothing of an event of another kind, which the relay gave and still lists: an
// audit that asked both kinds found the notes of the relay gone below a second, and its other events there. Source of
// truth: docs/spec/data.md#transitions ("The horizon of a kind") and the rows written here.
#[tokio::test]
async fn a_horizon_of_a_kind_is_of_that_kind_alone() {
    let db = TempDb::with_views().await;
    fixture::write(&db).await;
    reader_with_its_profile(&db).await;
    write_relays(&db, &[(23, "wss://drops.example".to_owned())]).await;
    let (note, other) = ("a2".repeat(32), "a1".repeat(32));
    let at = C1 + 1;
    let (from, to) = WINDOW;
    for (id, kind) in [(&note, 1), (&other, 7)] {
        for sql in [
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
                 ({kind}, unhex('{P1}'), {at}, unhex('{id}'), '', [], '', 0, 'full', {INS})"
            ),
            format!(
                "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
                 WHERE id = unhex('{id}')"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
                 ({at}, unhex('{id}'), 23, 'req', 0, fromUnixTimestamp64Milli({F1}), {INS}, {kind})"
            ),
        ] {
            db.clickhouse().query_raw(&sql).execute().await.unwrap();
        }
    }
    for sql in [
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, missing, unserved, status, compared) VALUES \
             (98, 23, 'anon', 'neg', '{{\"revisit\":true,\"audit\":true}}', {from}, {to}, \
              fromUnixTimestamp64Milli({S0}), fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 0, [], 'ok', 5)"
        ),
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) VALUES \
             (23, fromUnixTimestamp64Milli({S0} + 6 * {HOUR}), 98, 'anon', {from}, {C1} + 100, 10, [(0, 0), (2, 65535)])"
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let mut said = Vec::new();
    for id in [&note, &other] {
        said.push(
            presence(&db, "wss://drops.example", id, AT).await[0]
                .1
                .clone(),
        );
    }
    assert_eq!(said, ["absent", "served"]);
}
