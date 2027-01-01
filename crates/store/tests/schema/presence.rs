//! What the views say of an event and a relay: where it is and was, what vanished and why, and what was looked at. One
//! made record (`fixture`) is asked everything in each state that a reader can meet.

use std::collections::BTreeMap;

use bigbrotr_core::{EventId, Level, PubKey};
use bigbrotr_replay::cases::Cases;
use bigbrotr_store::ops::prune::{self, Action, History, KindList, Month, Poorer};
use bigbrotr_store::testkit::TempDb;
use futures_util::stream::{self, StreamExt as _};

use crate::fixture::{
    self, AHEAD, AT, C1, C5, DEC, DELETED, E1, E2, E3, E4, E5, E6, E7, E8, EXPIRED, F1, FROM, HOUR,
    LEFT, LIST_NEW, LIST_OLD, NOTE_ALONE, NOTE_NEW, NOTE_OLD, NOTE_OTHER, NOV, OCT, S0, TO, h,
    rows,
};

/// What one event is at one instant on the relays that a line names: the relay, the word, its reason or its cause, and the
/// hour of `not_found_at`.
type Case = (&'static str, i64, &'static [&'static str]);

/// The whole answer for E1 after all that happened.
const LAST: &[&str] = &[
    "announced id_only - -",
    "crowded not_checked not_provable -",
    "cut not_checked not_asked -",
    "early not_checked not_asked -",
    "heard not_checked not_asked -",
    "import no_longer_found unexplained 6",
    "import-late found - -",
    "import-read not_found - 1",
    "kinds not_checked not_asked -",
    "live no_longer_found unexplained 12",
    "login found - -",
    "main not_found - 2",
    "never not_found - 3",
    "off not_checked not_provable -",
    "refused not_checked refused -",
    "twin found - -",
    "unserved not_checked not_provable -",
    "unserved-later not_found - 2",
];

const CASES: &[Case] = &[
    // One instant after another: a change holds from the moment at which it was noticed, a reading from its end.
    (
        E1,
        h(2, 0) - 1,
        &[
            "import found - -",
            "import-read found - -",
            "main found - -",
            "never not_checked not_asked -",
        ],
    ),
    (
        E1,
        h(2, 0),
        &[
            "import-read not_found - 1",
            "main found - -",
            "never not_found - 1",
        ],
    ),
    (E1, h(3, 0), &["live found - -", "main not_found - 2"]),
    (
        E1,
        h(5, 0) - 1,
        &["live found - -", "never not_found - 3", "twin found - -"],
    ),
    (
        E1,
        h(5, 0),
        &[
            "import found - -",
            "live no_longer_found unexplained 5",
            "twin no_longer_found unexplained 5",
        ],
    ),
    (
        E1,
        h(7, 0) - 1,
        &[
            "import no_longer_found unexplained 6",
            "twin no_longer_found unexplained 5",
        ],
    ),
    (E1, h(7, 0), &["import-late found - -", "twin found - -"]),
    (E1, h(9, 0), &["live found - -"]),
    // Its id alone first, then the event.
    (E2, h(2, 0) - 1, &["announced id_only - -"]),
    (E2, h(2, 0), &["announced found - -"]),
    // After a login alone: a reading with none says nothing of it.
    (E3, AT, &["live found - -", "never not_found - 3"]),
    // A direct message: an event like the others.
    (
        E4,
        AT,
        &[
            "import no_longer_found unexplained 6",
            "live found - -",
            "never not_found - 3",
        ],
    ),
    // The month that a prune removes still, and a copy that came on a later day.
    (
        E5,
        h(50, 0) - 1,
        &[
            "live not_checked removed -",
            "never not_checked removed -",
            "twin not_checked removed -",
        ],
    ),
    (
        E5,
        h(50, 0),
        &[
            "live not_checked removed -",
            "never not_checked removed -",
            "twin found - -",
        ],
    ),
    (E6, AT, &["live found - -", "never not_checked not_asked -"]),
    // Through the alias address, until the relay was read by its other one.
    (E7, h(2, 0), &["main found - -"]),
    (E7, AT, &["main not_found - 2", "never not_found - 3"]),
    (
        E8,
        AT,
        &[
            "live not_found - 11.5",
            "main not_found - 2",
            "never not_found - 3",
        ],
    ),
    // Dated ahead of every reading, and there long before its date.
    (
        AHEAD,
        AT,
        &["live not_checked not_asked -", "never not_found - 3"],
    ),
    // A relay keeps the newest version alone, so its silence says nothing of an older one.
    (
        LIST_OLD,
        AT,
        &[
            "live no_longer_found superseded 5",
            "never not_checked not_provable -",
        ],
    ),
    (LIST_NEW, AT, &["never not_found - 3", "twin found - -"]),
    (NOTE_OLD, AT, &["never not_checked not_provable -"]),
    (NOTE_NEW, AT, &["never not_found - 3", "twin found - -"]),
    (NOTE_OTHER, AT, &["never not_found - 3"]),
    (NOTE_ALONE, AT, &["never not_found - 3"]),
    // Why it vanished. The author of LEFT named one of the two relays.
    (
        EXPIRED,
        AT,
        &[
            "live no_longer_found expired 5",
            "twin no_longer_found expired 6",
        ],
    ),
    (DELETED, AT, &["live no_longer_found deleted 5"]),
    (
        LEFT,
        AT,
        &[
            "announced no_longer_found unexplained 5",
            "live no_longer_found deleted 5",
        ],
    ),
];

/// The copies of the event `id` at the instant `at` on `relay`, or on every one with `''`: `bb.copy_at` and `bb.copies_at`
/// are this view without its reason, its cause and its moves.
fn copies(relay: &str, id: &str, at: &str) -> String {
    format!(
        "bigbrotr.event_copies(relay = '{relay}', id = '{id}', at = {at}, \
         event = (SELECT facts FROM bigbrotr.event_facts(id = '{id}')))"
    )
}

/// A line for each relay of `from`, in the form of a `Case`, sorted.
fn lines_of(from: &str) -> String {
    format!(
        "SELECT concat(replaceRegexpOne(relay, '^wss://(.*)[.]example$', '\\\\1'), ' ', if(id_only, 'id_only', state), ' ', \
         coalesce(reason, cause, '-'), ' ', ifNull(toString((toUnixTimestamp64Milli(not_found_at) - {S0}) / {HOUR}), '-')) AS line FROM {from} ORDER BY line"
    )
}

/// The answer of every relay.
async fn everywhere(db: &TempDb, id: &str, at: i64) -> Vec<String> {
    let at = format!("fromUnixTimestamp64Milli({at}, 'UTC')");
    rows(db, &lines_of(&copies("", id, &at))).await
}

/// The answer of the relay `host` alone.
async fn on(db: &TempDb, host: &str, id: &str, at: i64) -> Vec<String> {
    let at = format!("fromUnixTimestamp64Milli({at}, 'UTC')");
    rows(
        db,
        &lines_of(&copies(&format!("wss://{host}.example"), id, &at)),
    )
    .await
}

/// The answers of `asked`, some at a time: a user has 16 slots.
async fn some_at_a_time<T>(asked: impl IntoIterator<Item = impl Future<Output = T>>) -> Vec<T> {
    stream::iter(asked).buffered(12).collect().await
}

/// Asks each case of every relay, and of the first one that it names alone.
async fn judge(db: &TempDb, t: &mut Cases, state: &str, cases: &[Case]) {
    let host = |line: &str| line.split(' ').next().unwrap().to_owned();
    let all = some_at_a_time(cases.iter().map(|&(id, at, _)| everywhere(db, id, at))).await;
    let one = some_at_a_time(cases.iter().map(|&(id, at, want)| async move {
        on(db, want[0].split(' ').next().unwrap(), id, at).await
    }))
    .await;
    for ((&(id, at, want), mut all), one) in cases.iter().zip(all).zip(one) {
        t.case(format!("{state}: {} at {} ms", &id[..10], at - S0));
        all.retain(|line| want.iter().any(|w| host(w) == host(line)));
        t.eq(all.iter().map(String::as_str).collect::<Vec<_>>(), want);
        t.eq(one, &want[..1]);
    }
}

/// The proof of a reading that got to its end, or did not.
fn reading(
    (started_ms, ended_ms): (i64, i64),
    (from, to, read_back_to): (u64, u64, u64),
    listed: &str,
    end: (&str, &str),
) -> String {
    let (outcome, reason) = end;
    format!(
        r#"{{"reading":{{"with_auth":false,"started_ms":{started_ms},"ended_ms":{ended_ms},"created_from":{from},"created_to":{to},"read_back_to":{read_back_to},"listed":{listed},"outcome":"{outcome}","reason":"{reason}"}}}}"#
    )
}

fn change(method: &str, with_auth: bool, import_id: &str, noticed_ms: i64) -> String {
    format!(
        r#"{{"change":{{"method":"{method}","with_auth":{with_auth},"import_id":{import_id},"noticed_ms":{noticed_ms}}}}}"#
    )
}

/// The other questions, each with its whole answer: while the prune of 2026-10 runs, or once it ended.
fn questions(is_pruned: bool) -> Vec<(String, Vec<String>)> {
    let lines = |rows: &[&str]| rows.iter().map(|r| (*r).to_owned()).collect::<Vec<_>>();
    let proofs = [
        ("cut", "{}".to_owned()),
        ("import", change("import", false, "1", h(6, 0))),
        ("live", change("req", false, "null", h(12, 0))),
        ("login", change("req", true, "null", F1 + 9_000)),
        (
            "never",
            reading(
                (h(3, 0), h(4, 0)),
                (0, 4_000_000_000, 0),
                "null",
                ("complete", ""),
            ),
        ),
        (
            "off",
            reading(
                (h(119, 0), h(121, 0)),
                (FROM, TO, FROM),
                "null",
                ("complete", ""),
            ),
        ),
        (
            "refused",
            reading(
                (h(2, 0), h(3, 0)),
                (0, TO, C1 + 500),
                "null",
                ("refused", "auth-required"),
            ),
        ),
        (
            "unserved",
            reading(
                (F1 + HOUR, F1 + 2 * HOUR),
                (FROM, TO, FROM),
                "1",
                ("complete", ""),
            ),
        ),
    ];
    let hosts: Vec<String> = proofs
        .iter()
        .map(|(host, _)| format!("'wss://{host}.example'"))
        .collect();
    let moves = |host: &str| {
        format!(
            "SELECT toString(moves) FROM bigbrotr.event_copies(relay = 'wss://{host}.example', id = '{E1}', \
             at = fromUnixTimestamp64Milli({AT}, 'UTC'), event = (SELECT facts FROM bigbrotr.event_facts(id = '{E1}')))"
        )
    };
    let coverage = |url: &str, with_auth: bool| {
        format!(
            "SELECT concat(toString(toInt64(created_from) - {C1}), ' ', toString(toInt64(created_to) - {C1}), ' ', toString(kinds), ' ', \
             toString(readings)) FROM bb.coverage(relay = '{url}', with_auth = {with_auth}) ORDER BY created_from"
        )
    };
    let stretch = |from: u64, to: u64, kinds: &str, readings: u64| {
        let of = |s: u64| i64::try_from(s).unwrap() - i64::try_from(C1).unwrap();
        format!("{} {} {kinds} {readings}", of(from), of(to))
    };
    let every = "[(0,65535)]";
    let around = vec![stretch(FROM, TO, every, 1)];
    let ms = |ms: i64| ms - S0;
    // the end of what the second reading of `never` can say
    let second = S0 / 1_000 + 3 * 3_600 + 1;
    vec![
        (
            format!(
                "SELECT proof FROM bb.copies_at(id = '{E1}', at = fromUnixTimestamp64Milli({AT}, 'UTC')) \
                 WHERE relay IN ({}) ORDER BY relay",
                hosts.join(", ")
            ),
            proofs.into_iter().map(|(_, proof)| proof).collect(),
        ),
        (
            moves("live"),
            vec![format!(
                "[('found',{F1},'live'),('not_found',{},'unexplained'),('found_again',{},'req'),('not_found',{},'unexplained')]",
                h(5, 0),
                h(9, 0),
                h(12, 0)
            )],
        ),
        // The alias said the same a second later, and is no change of the relay.
        (
            moves("twin"),
            vec![format!(
                "[('found',{},'req'),('not_found',{},'unexplained')]",
                F1 + 6_000,
                h(5, 0)
            )],
        ),
        (
            format!(
                "SELECT concat(relay, ' ', if(url = relay, '-', url), ' ', toString(change_number), ' ', state, ' ', method, ' ', \
                 toString(with_auth), ' ', ifNull(toString(import_id), '-'), ' ', toString(toUnixTimestamp64Milli(noticed_at) - {S0}), ' ', \
                 ifNull(toString(delay_ms), '-')) FROM bb.copy_changes_of(id = '{E1}') \
                 WHERE relay IN ('wss://live.example', 'wss://twin.example', 'wss://import.example') ORDER BY relay, url, change_number"
            ),
            vec![
                format!("wss://import.example - 0 found import false 1 {} -", ms(F1 + 11_000)),
                format!("wss://import.example - 1 not_found import false 1 {} -", ms(h(6, 0))),
                format!("wss://live.example - 0 found live false - {} 100000", ms(F1)),
                format!("wss://live.example - 1 not_found req false - {} -", ms(h(5, 0))),
                format!("wss://live.example - 2 found_again req false - {} -", ms(h(9, 0))),
                format!("wss://live.example - 3 not_found req false - {} -", ms(h(12, 0))),
                format!("wss://twin.example ws://twin.example 0 found req false - {} -", ms(F1 + 7_000)),
                format!("wss://twin.example ws://twin.example 1 not_found req false - {} -", ms(h(5, 0))),
                format!("wss://twin.example - 0 found req false - {} -", ms(F1 + 6_000)),
            ],
        ),
        (
            format!("SELECT ifNull(toString(delay_ms), 'none') FROM bb.copy_changes_of(id = '{E6}')"),
            lines(&["none"]),
        ),
        // The scan view has each change once, with its first day. The prune took one of E5.
        (
            "SELECT concat(toString(count()), ' ', toString(countIf(state = 'not_found'))) FROM bb.copy_changes".to_owned(),
            lines(if is_pruned { &["41 13"] } else { &["42 13"] }),
        ),
        (
            format!(
                "SELECT concat(relay, ' ', toString(change_number), ' ', toString(insert_day)) FROM bb.copy_changes \
                 WHERE id = '{E1}' AND url = 'wss://live.example' AND created_at = {C1} ORDER BY change_number"
            ),
            lines(&[
                "wss://live.example 0 2026-11-01",
                "wss://live.example 1 2026-12-01",
                "wss://live.example 2 2026-12-01",
                "wss://live.example 3 2026-12-01",
            ]),
        ),
        ("SELECT toString(count()) FROM bb.readings".to_owned(), lines(&["20"])),
        (
            format!(
                "SELECT concat(url, ' ', toString(relay_url_id), ' ', looks_at, ' ', toString(outcome), ' ', ifNull(reason, '-'), ' ', \
                 ifNull(toString(toInt64(read_back_to) - {C1}), '-'), ' ', toString((toUnixTimestamp64Milli(ended_at) - {S0}) / {HOUR})) \
                 FROM bb.readings WHERE relay_url_id IN (7, 19) ORDER BY relay_url_id"
            ),
            lines(&[
                "wss://refused.example 7 past refused auth-required 500 3",
                "wss://heard.example 19 live interrupted connection-lost - 1",
            ]),
        ),
        (coverage("wss://live.example", false), vec![stretch(FROM, TO, every, 3)]),
        // By either address, and what one of them was asked is of the relay.
        (coverage("wss://main.example", false), around.clone()),
        (coverage("ws://main.example", false), around.clone()),
        (coverage("wss://refused.example", false), vec![stretch(C1 + 500, TO, every, 1)]),
        (
            coverage("wss://kinds.example", false),
            vec![stretch(FROM, TO, "[(0,0),(2,65535)]", 1)],
        ),
        // Nothing of the seconds after it began.
        (coverage("wss://early.example", false), vec![stretch(FROM, C1 - 9, every, 1)]),
        (coverage("wss://unserved.example", false), around),
        (coverage("wss://login.example", true), Vec::new()),
        (coverage("wss://nowhere.example", false), Vec::new()),
        // A removal of a month takes none of the kinds of `STANDING`, so they have a stretch of their own, which has the
        // month. The one of `pruned` ended before the second reading began, which so says all again.
        (
            "SELECT concat(toString(created_from), ' ', toString(created_to), ' ', toString(readings)) \
             FROM bb.coverage(relay = 'wss://never.example', with_auth = false) ORDER BY created_from, created_to"
                .to_owned(),
            if is_pruned {
                vec![
                    format!("0 {OCT} 1"),
                    format!("0 {TO} 1"),
                    format!("0 {second} 1"),
                    format!("{NOV} {TO} 1"),
                ]
            } else {
                vec![
                    format!("0 {OCT} 2"),
                    format!("0 {second} 2"),
                    format!("{NOV} {second} 2"),
                ]
            },
        ),
    ]
}

// Property: each view says of an event and a relay what the script of the made record says, at each instant: with every row
// written three times in parts that no merge joined, merged, and after the prune of a month ended. Source of truth: `fixture::changes` and `fixture::readings`, answered by hand here.
#[tokio::test]
async fn each_question_has_its_answer_in_every_state() {
    let db = TempDb::without_fsync().await;
    let mut t = Cases::default();
    fixture::write(&db).await;
    fixture::again(&db).await;
    fixture::again(&db).await;
    for state in ["not merged", "merged", "pruned"] {
        match state {
            "merged" => fixture::merge(&db).await,
            // The rows that it removes, and its end at 02:30, before `never` was read again.
            "pruned" => {
                for sql in [
                    format!(
                        "DELETE FROM copy_changes WHERE created_at = {C5} AND insert_day <= {DEC}"
                    ),
                    format!("DELETE FROM events WHERE created_at = {C5}"),
                    format!(
                        "INSERT INTO prune_log SELECT * REPLACE ('done' AS state, 3 AS step, \
                         fromUnixTimestamp64Milli({}, 'UTC') AS updated) FROM prune_log FINAL",
                        h(2, 30)
                    ),
                ] {
                    db.clickhouse().query(&sql).execute().await.unwrap();
                }
            }
            _ => {}
        }
        t.case(format!("{state}: every relay"));
        t.eq(everywhere(&db, E1, AT).await, LAST);
        // Before anything came, the three relays that collect read by then.
        t.eq(
            everywhere(&db, E1, F1 - 1).await,
            ["early", "heard", "live"].map(|r| format!("{r} not_checked not_asked -")),
        );
        t.eq(
            on(&db, "unread", E1, AT).await,
            ["unread not_checked not_asked -"],
        );
        t.eq(on(&db, "nowhere", E1, AT).await, [""; 0]);
        let is_pruned = state == "pruned";
        let mut cases = CASES.to_vec();
        if is_pruned {
            cases.retain(|(id, ..)| *id != E5);
            cases.push((
                E5,
                AT,
                &[
                    "live not_checked removed -",
                    "never not_found - 3",
                    "twin found - -",
                ],
            ));
        }
        judge(&db, &mut t, state, &cases).await;
        let questions = questions(is_pruned);
        let got = some_at_a_time(questions.iter().map(|(sql, _)| rows(&db, sql))).await;
        for ((sql, want), got) in questions.iter().zip(got) {
            t.case(format!("{state}: {sql}"));
            t.eq(&got, want);
        }
        // An id in capitals is the same one; a text that is a part of an id, or an id that only starts as E1 does, is none.
        t.case(format!("{state}: other ids"));
        t.eq(everywhere(&db, &E1.to_uppercase(), AT).await, LAST);
        for id in [
            "",
            &E1[..16],
            &E1[..62],
            &format!("{E1}00"),
            &format!("{}00", &E1[..62]),
        ] {
            t.eq(everywhere(&db, id, AT).await, [""; 0]);
        }
    }
}

/// The authors of the prune test. PC has the first 4 bytes of PA, which the locators hold.
const PA: &str = "aaaaaaaa11111111111111111111111111111111111111111111111111111111";
const PB: &str = "bbbbbbbb22222222222222222222222222222222222222222222222222222222";
const PC: &str = "aaaaaaaa33333333333333333333333333333333333333333333333333333333";

/// One event of the prune test: its name, whose bytes make the id, its author, kind and created_at.
type Pruned = (&'static str, &'static str, u16, u64);

fn id_of(name: &str) -> String {
    hex::encode(format!("{name:_<32}"))
}

fn bytes(hex_text: &str) -> [u8; 32] {
    hex::decode(hex_text).unwrap().try_into().unwrap()
}

async fn write(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query_raw(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{sql:.300}: {e}"));
}

/// The events as collect writes them at `seen` ms, served by relay 1: the bodies, their locators and their changes.
async fn arrive(db: &TempDb, events: &[Pruned], seen: i64) {
    let day = seen / 86_400_000;
    let rows = |row: &dyn Fn(String, &Pruned) -> String| {
        let rows: Vec<String> = events.iter().map(|e| row(id_of(e.0), e)).collect();
        rows.join(", ")
    };
    let bodies = rows(&|id, (_, author, kind, at)| {
        format!("({kind}, unhex('{author}'), {at}, unhex('{id}'), 'x', 1, 'full', {day})")
    });
    let locators = rows(&|id, (_, author, kind, at)| {
        format!(
            "(substring(unhex('{id}'), 1, 8), {at}, {kind}, substring(unhex('{author}'), 1, 4))"
        )
    });
    let changes = rows(&|id, (_, _, kind, at)| {
        format!(
            "({at}, unhex('{id}'), 1, 'req', ({day}, fromUnixTimestamp64Milli({seen}), ''), {kind})"
        )
    });
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, content, content_len, level, insert_day) VALUES {bodies}"
        ),
        format!("INSERT INTO ids VALUES {locators}"),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) VALUES {changes}"
        ),
    ] {
        write(db, &sql).await;
    }
}

/// A complete reading of every kind and second by `relay`, that began at `at` ms and took a minute.
fn read_all(relay: u32, at: i64) -> String {
    format!(
        "INSERT INTO readings (relay_url_id, started_at, looks_at, with_auth, kinds, created_from, created_to, read_back_to, ended_at, outcome, insert_day) \
         SELECT {relay}, fromUnixTimestamp64Milli({at}), 'past', false, [(0, 65535)], 0, {}, 0, \
           fromUnixTimestamp64Milli({at} + 60000), 'complete', {}",
        u64::MAX,
        at / 86_400_000
    )
}

/// The word or the reason of each event on the two relays, with the number and the form of the prune that is the proof.
async fn words(db: &TempDb, events: &[Pruned]) -> BTreeMap<&'static str, Vec<String>> {
    let asked = events.iter().map(|&(name, ..)| async move {
        // 2100-01-01: after all
        let sql = format!(
            "SELECT trim(concat(ifNull(reason, state), ' ', JSONExtractRaw(proof, 'prune', 'id'), ' ', \
             JSONExtractString(proof, 'prune', 'what'))) \
             FROM {} ORDER BY relay",
            copies("", &id_of(name), "'2100-01-01 00:00:00.000'")
        );
        (name, rows(db, &sql).await)
    });
    some_at_a_time(asked).await.into_iter().collect()
}

// Property: after each form of prune, an event whose copies it took is unknown with that prune as its proof, on the relay
// that had it and on the one that was read and did not have it, or has no answer where nothing in the record names its time
// and its kind any more, until it comes again; and every other event keeps its answers: the first second
// after the month, an author with the same first 4 bytes, one that only lost its body. What a relay sends again after the
// prune is there; `--kinds` with no month and `--author` take nothing that is dated after them. A reading that begins after
// the prunes says again what is not there. Source of truth: what each form deletes, and the events written here.
#[tokio::test]
async fn what_a_prune_took_is_unknown_until_it_is_read_again() {
    let db = TempDb::without_fsync().await;
    crate::canon_loader(&db).await;
    let start = |month: &str| Month::parse(month).unwrap().start_s();
    let jan = start("2025-01");
    let mut events: Vec<Pruned> = vec![
        ("before_2020", PB, 1, 1_500_000_000),
        ("october", PB, 1, start("2024-10") + 86_400),
        ("kind_7_december", PB, 7, jan - 1),
        ("kind_7_january", PB, 7, jan),
        ("kind_7_from_2040", PB, 7, 4_000_000_000),
        ("kind_9", PB, 9, jan + 10),
        ("author", PA, 1, jan + 20),
        ("author_future", PA, 1, 4_000_000_001),
        ("author_prefix", PC, 1, jan + 30),
        ("id", PB, 1, jan + 40),
        ("id_again", PB, 1, jan + 50),
        ("level", PB, 30, jan + 60),
        ("kept", PB, 1, jan + 70),
    ];
    write(
        &db,
        "INSERT INTO relay_urls (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), (2, 'wss://b.example', 'clearnet', 2)",
    )
    .await;
    arrive(&db, &events, F1).await;
    for relay in [1, 2] {
        write(&db, &read_all(relay, S0)).await;
    }
    let both = |a: &str, b: &str| vec![a.to_owned(), b.to_owned()];
    let mut want: BTreeMap<_, _> = events
        .iter()
        .map(|e| (e.0, both("found", "not_found")))
        .collect();
    assert_eq!(words(&db, &events).await, want);

    let kind = |kind: u16, before: Option<&str>, to: Option<Poorer>| Action::Kinds {
        list: KindList::parse(&kind.to_string()).unwrap(),
        to,
        before: before.map(|m| Month::parse(m).unwrap()),
        stores: vec![if to.is_some() {
            Level::Lean
        } else {
            Level::Skip
        }],
    };
    let november = Action::Before {
        month: Month::parse("2024-11").unwrap(),
        since: History::LiveOnly,
    };
    let id = |name| Action::Id(EventId(bytes(&id_of(name))));
    let forms: [(Action, &str, &[&str]); 7] = [
        (november, "months", &["before_2020", "october"]),
        (kind(7, Some("2025-01"), None), "kind", &["kind_7_december"]),
        (kind(9, None, None), "kind", &["kind_9"]),
        (
            Action::Author(PubKey(bytes(PA))),
            "author",
            &["author", "author_future"],
        ),
        (id("id"), "id", &["id"]),
        (id("id_again"), "id", &["id_again"]),
        (kind(30, None, Some(Poorer::Lean)), "level", &[]),
    ];
    for (n, (action, what, gone)) in (1..).zip(forms) {
        let name = action.name();
        let doc = prune::apply(db.store(), action, Some(&name), false)
            .await
            .unwrap();
        // Each kind of a list has a number of its own.
        assert_eq!(
            (
                doc.id.or(doc.kinds.first().and_then(|k| k.id)),
                doc.what.as_str()
            ),
            (Some(n), what)
        );
        for name in gone {
            let removed = format!("removed {n} {what}");
            want.insert(name, both(&removed, &removed));
        }
    }
    let mut first = want.clone();
    for name in ["kind_7_december", "kind_9", "author", "author_future"] {
        first.insert(name, Vec::new());
    }
    assert_eq!(words(&db, &events).await, first);
    // This one does not come again.
    want.insert("author_future", Vec::new());

    // The relay sends five of them again after the last prune, and events that are new here: of the second in which
    // `--kinds 9` and `--author` started, and of the next one.
    let started: Vec<i64> = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(at) FROM prune_log FINAL ORDER BY id")
        .fetch_all()
        .await
        .unwrap();
    let ended: i64 = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(max(updated)) FROM prune_log")
        .fetch_one()
        .await
        .unwrap();
    let second = |prune: usize| u64::try_from(started[prune - 1] / 1_000).unwrap();
    let mut sent = events.clone();
    sent.retain(|e| ["october", "kind_7_december", "kind_9", "author", "id_again"].contains(&e.0));
    for (event, elsewhere) in [
        (("kind_9_at", PB, 9, second(3)), "removed 3 kind"),
        (("kind_9_after", PB, 9, second(3) + 1), "not_asked"),
        (("author_at", PA, 1, second(4)), "removed 4 author"),
        (("author_after", PA, 1, second(4) + 1), "not_asked"),
    ] {
        want.insert(event.0, both("found", elsewhere));
        events.push(event);
        sent.push(event);
    }
    arrive(&db, &sent, ended + 1).await;
    for (name, ..) in &sent {
        want.get_mut(name).unwrap()[0] = "found".to_owned();
    }
    assert_eq!(words(&db, &events).await, want);

    // Read again, by the relay that never had one.
    write(&db, &read_all(2, ended + 5_000)).await;
    // `id` is named by its removal alone: with its time and its kind gone, no reading says anything of it.
    for (_, on) in want
        .iter_mut()
        .filter(|(name, on)| **name != "id" && !on.is_empty())
    {
        on[1] = "not_found".to_owned();
    }
    assert_eq!(words(&db, &events).await, want);
}

/// The answer of `sql`, and the rows that it read, both with `phase` in the comment of the statement.
async fn cost(db: &TempDb, sql: &str, phase: &str) -> (Vec<String>, u64) {
    let got = rows(db, &format!("{sql} SETTINGS log_comment = '{phase}'")).await;
    let read: Vec<u64> = db
        .query_log(
            &format!(
                "SELECT read_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                 AND log_comment = '{phase}'"
            ),
            1,
        )
        .await;
    (got, read[0])
}

// Property (hostile sizes): what an answer about one event reads does not grow with what a stranger writes beside it:
// 1,000,000 copies in its own second, 300,000 readings of another relay, 300,000 lists of its author with a `d` tag of
// their own. It is exact for an event on 20,000 relays, and beside a prune of 100,000 ids and one of 65,532 kinds, whose first
// and last entry count and the next one does not. Source of truth: the numbers written here, and `read_rows` of the engine.
#[tokio::test]
async fn an_answer_does_not_grow_with_what_stands_beside_it() {
    let db = TempDb::without_fsync().await;
    crate::canon_loader(&db).await;
    let at = "'2100-01-01 00:00:00.000'";
    let id = |n: u64| format!("lower(hex(SHA256('{n}')))");
    let mut ids = Vec::new();
    for n in [0, 1, 99_999, 100_000, 200_000] {
        ids.extend(rows(&db, &format!("SELECT {}", id(n))).await);
    }
    for sql in [
        "INSERT INTO relay_urls (id, url, network, host) SELECT number + 1, concat('wss://r', toString(number + 1), '.example'), 'clearnet', number + 1 \
         FROM numbers(20001)"
            .to_owned(),
        // One second with 200,001 events of kind 30023, each with a `d` tag of its own, on 5 relays each.
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, insert_day) \
             SELECT 30023, unhex('{PA}'), {C1}, SHA256(toString(number)), [['d', toString(number)]], 1, 'full', 20758 FROM numbers(200001)"
        ),
        "INSERT INTO ids SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events".to_owned(),
        "INSERT INTO current SELECT kind, pubkey, tags[1][2], (created_at, bitNot(id)), 1 FROM events".to_owned(),
        "INSERT INTO derived_state (tbl, done_insert_day, state, updated) VALUES ('current', 20758, 'ok', now64(3))".to_owned(),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) \
             SELECT {C1}, SHA256(toString(number % 200000)), 1 + intDiv(number, 200000), 'req', (20758, fromUnixTimestamp64Milli({F1}), ''), 30023 \
             FROM numbers(1000000)"
        ),
        // The last event is on every relay but one, which was read, and one of them lost it.
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) \
             SELECT {C1}, SHA256('200000'), number + 1, 'req', (20758, fromUnixTimestamp64Milli({F1}), ''), 30023 FROM numbers(20000)"
        ),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, first, kind) \
             VALUES ({C1}, SHA256('200000'), 20000, 1, 'req', ({DEC}, fromUnixTimestamp64Milli({S0}), ''), 30023)"
        ),
        "INSERT INTO readings (relay_url_id, started_at, looks_at, with_auth, kinds, created_from, created_to, read_back_to, ended_at, outcome, insert_day) \
         SELECT if(number < 300000, 2, 7), toDateTime64('2026-11-02 00:00:00', 3, 'UTC') + number, 'past', false, [(0, 65535)], 0, 1793577600, 0, \
           toDateTime64('2026-11-02 00:00:01', 3, 'UTC') + number, 'complete', 20759 + intDiv(number, 86400) FROM numbers(300001)"
            .to_owned(),
        read_all(20_001, S0),
    ] {
        write(&db, &sql).await;
    }
    let of_one = |relay: u32, id: &str| {
        format!(
            "SELECT concat(state, ' ', ifNull(reason, '-')) FROM {}",
            copies(&format!("wss://r{relay}.example"), id, at)
        )
    };
    let (got, read) = cost(&db, &of_one(1, &ids[0]), "one").await;
    assert_eq!(got, ["found -"]);
    // the registry of 20,001 relays more than once, and some granules of the others
    assert!(read < 150_000, "one relay: {read} rows");
    let (got, read) = cost(&db, &of_one(7, &ids[0]), "missed").await;
    assert_eq!(got, ["not_found -"]);
    assert!(read < 150_000, "a relay without it: {read} rows");
    let changes = format!(
        "SELECT toString(count()) FROM bb.copy_changes_of(id = '{}')",
        ids[0]
    );
    let (got, read) = cost(&db, &changes, "changes").await;
    assert_eq!(got, ["5"]);
    assert!(read < 100_000, "its changes: {read} rows");
    let everywhere = format!(
        "SELECT concat(state, ' ', ifNull(cause, '-'), ' ', toString(count())) AS line FROM {} GROUP BY ALL ORDER BY line",
        copies("", &ids[4], at)
    );
    assert_eq!(
        rows(&db, &everywhere).await,
        [
            "found - 19999",
            "no_longer_found unexplained 1",
            "not_found - 1"
        ]
    );

    for (n, what, arg) in [
        (
            1,
            "id",
            "(SELECT toJSONString(groupArray(lower(hex(SHA256(toString(number)))))) FROM numbers(100000))",
        ),
        (
            2,
            "kind",
            "(SELECT concat('{\"kinds\":', toJSONString(range(4, 65536)), ',\"before\":202601}'))",
        ),
    ] {
        write(
            &db,
            &format!(
                "INSERT INTO prune_log SELECT {n}, toDateTime64('2099-01-01 00:00:00', 3, 'UTC'), '{what}', {arg}, \
                 ['copy_changes'], 'done', 1, 1, toDateTime64('2099-01-01 00:00:00', 3, 'UTC')"
            ),
        )
        .await;
    }
    let old = [
        ("kind_3", PB, 3, 1_700_000_000),
        ("kind_4", PB, 9, 1_700_000_000),
        ("last_kind", PB, 65_535, 1_700_000_000),
    ];
    arrive(&db, &old, F1).await;
    let named = [
        ids[0].clone(),
        ids[2].clone(),
        ids[3].clone(),
        id_of("kind_3"),
        id_of("kind_4"),
        id_of("last_kind"),
    ];
    let got = some_at_a_time(named.iter().map(|id| {
        let (db, sql) = (&db, of_one(20_001, id));
        async move { rows(db, &sql).await.concat() }
    }))
    .await;
    let removed = "not_checked removed";
    assert_eq!(
        got,
        [
            removed,
            removed,
            "not_found -",
            "not_found -",
            removed,
            removed
        ]
    );
}
