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
/// hour of `absent_as_of`.
type Case = (&'static str, i64, &'static [&'static str]);

/// The whole answer for E1 after all that happened.
const LAST: &[&str] = &[
    "announced announced - -",
    "crowded unknown not_provable -",
    "cut unknown not_asked -",
    "early unknown not_asked -",
    "heard unknown not_asked -",
    "import absent unexplained 6",
    "import-late served - -",
    "import-read absent - 1",
    "kinds unknown not_asked -",
    "live absent unexplained 12",
    "login served - -",
    "main absent - 2",
    "never absent - 3",
    "off unknown not_provable -",
    "refused unknown refused -",
    "twin served - -",
    "unserved unknown not_provable -",
    "unserved-later absent - 2",
];

const CASES: &[Case] = &[
    // One instant after another: a change holds from the moment at which it was noticed, a reading from its end.
    (
        E1,
        h(2, 0) - 1,
        &[
            "import served - -",
            "import-read served - -",
            "main served - -",
            "never unknown not_asked -",
        ],
    ),
    (
        E1,
        h(2, 0),
        &[
            "import-read absent - 1",
            "main served - -",
            "never absent - 1",
        ],
    ),
    (E1, h(3, 0), &["live served - -", "main absent - 2"]),
    (
        E1,
        h(5, 0) - 1,
        &["live served - -", "never absent - 3", "twin served - -"],
    ),
    (
        E1,
        h(5, 0),
        &[
            "import served - -",
            "live absent unexplained 5",
            "twin absent unexplained 5",
        ],
    ),
    (
        E1,
        h(7, 0) - 1,
        &["import absent unexplained 6", "twin absent unexplained 5"],
    ),
    (E1, h(7, 0), &["import-late served - -", "twin served - -"]),
    (E1, h(9, 0), &["live served - -"]),
    // Announced first, then served.
    (E2, h(2, 0) - 1, &["announced announced - -"]),
    (E2, h(2, 0), &["announced served - -"]),
    // After a login alone: a reading with none says nothing of it.
    (E3, AT, &["live served - -", "never absent - 3"]),
    // Of a restricted kind nobody says that it is not there.
    (
        E4,
        AT,
        &[
            "import unknown restricted_kind -",
            "live served - -",
            "never unknown restricted_kind -",
        ],
    ),
    // The month that a prune removes still, and a copy that came on a later day.
    (
        E5,
        h(50, 0) - 1,
        &[
            "live unknown removed -",
            "never unknown removed -",
            "twin unknown removed -",
        ],
    ),
    (
        E5,
        h(50, 0),
        &[
            "live unknown removed -",
            "never unknown removed -",
            "twin served - -",
        ],
    ),
    (E6, AT, &["live served - -", "never unknown not_asked -"]),
    // Through the alias address, until the relay was read by its other one.
    (E7, h(2, 0), &["main served - -"]),
    (E7, AT, &["main absent - 2", "never absent - 3"]),
    (
        E8,
        AT,
        &["live absent - 11.5", "main absent - 2", "never absent - 3"],
    ),
    // Dated ahead of every reading, and there long before its date.
    (AHEAD, AT, &["live unknown not_asked -", "never absent - 3"]),
    // A relay keeps the newest version alone, so its silence says nothing of an older one.
    (
        LIST_OLD,
        AT,
        &["live absent superseded 5", "never unknown not_provable -"],
    ),
    (LIST_NEW, AT, &["never absent - 3", "twin served - -"]),
    (NOTE_OLD, AT, &["never unknown not_provable -"]),
    (NOTE_NEW, AT, &["never absent - 3", "twin served - -"]),
    (NOTE_OTHER, AT, &["never absent - 3"]),
    (NOTE_ALONE, AT, &["never absent - 3"]),
    // Why it vanished. The author of LEFT named one of the two relays.
    (
        EXPIRED,
        AT,
        &["live absent expired 5", "twin absent expired 6"],
    ),
    (DELETED, AT, &["live absent deleted 5"]),
    (
        LEFT,
        AT,
        &["announced absent unexplained 5", "live absent deleted 5"],
    ),
];

/// A line for each relay of `from`, in the form of a `Case`, sorted.
fn lines_of(from: &str) -> String {
    format!(
        "SELECT concat(replaceRegexpOne(relay, '^wss://(.*)[.]example$', '\\\\1'), ' ', presence, ' ', coalesce(reason, cause, '-'), ' ', \
         ifNull(toString((toUnixTimestamp64Milli(absent_as_of) - {S0}) / {HOUR}), '-')) AS line FROM bb.{from} ORDER BY line"
    )
}

/// The answer of `bb.presence_of`.
async fn everywhere(db: &TempDb, id: &str, at: i64) -> Vec<String> {
    let at = format!("fromUnixTimestamp64Milli({at}, 'UTC')");
    rows(
        db,
        &lines_of(&format!("presence_of(id = '{id}', at = {at})")),
    )
    .await
}

/// The answer of `bb.presence` for the relay `host`.
async fn on(db: &TempDb, host: &str, id: &str, at: i64) -> Vec<String> {
    let at = format!("fromUnixTimestamp64Milli({at}, 'UTC')");
    let one = format!("presence(relay = 'wss://{host}.example', id = '{id}', at = {at})");
    rows(db, &lines_of(&one)).await
}

/// The answers of `asked`, some at a time: a user has 16 slots.
async fn some_at_a_time<T>(asked: impl IntoIterator<Item = impl Future<Output = T>>) -> Vec<T> {
    stream::iter(asked).buffered(12).collect().await
}

/// Asks each case of `bb.presence_of`, and of `bb.presence` for the first relay that it names.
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
    method: &str,
    (started_ms, ended_ms): (i64, i64),
    (t_from, t_to, reached): (u64, u64, u64),
    end: (&str, &str),
) -> String {
    let (outcome, reason) = end;
    format!(
        r#"{{"reading":{{"method":"{method}","access":"anon","started_ms":{started_ms},"ended_ms":{ended_ms},"t_from":{t_from},"t_to":{t_to},"reached":{reached},"outcome":"{outcome}","reason":"{reason}"}}}}"#
    )
}

fn change(method: &str, access: &str, import_id: &str, noticed_ms: i64) -> String {
    format!(
        r#"{{"change":{{"method":"{method}","access":"{access}","import_id":{import_id},"noticed_ms":{noticed_ms}}}}}"#
    )
}

/// The other questions, each with its whole answer: while the prune of 2026-10 runs, or once it ended.
fn questions(is_pruned: bool) -> Vec<(String, Vec<String>)> {
    let lines = |rows: &[&str]| rows.iter().map(|r| (*r).to_owned()).collect::<Vec<_>>();
    let proofs = [
        ("cut", "{}".to_owned()),
        ("import", change("import", "anon", "1", h(6, 0))),
        ("live", change("req", "anon", "null", h(12, 0))),
        ("login", change("req", "auth", "null", F1 + 9_000)),
        (
            "never",
            reading(
                "req",
                (h(3, 0), h(4, 0)),
                (0, 4_000_000_000, 0),
                ("complete", ""),
            ),
        ),
        (
            "off",
            reading(
                "req",
                (h(119, 0), h(121, 0)),
                (FROM, TO, FROM),
                ("complete", ""),
            ),
        ),
        (
            "refused",
            reading(
                "req",
                (h(2, 0), h(3, 0)),
                (0, TO, C1 + 500),
                ("refused", "auth-required"),
            ),
        ),
        (
            "unserved",
            reading(
                "neg",
                (F1 + HOUR, F1 + 2 * HOUR),
                (FROM, TO, FROM),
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
            "SELECT toString(moves) FROM bigbrotr.event_presence(relay = 'wss://{host}.example', id = '{E1}', \
             at = fromUnixTimestamp64Milli({AT}, 'UTC'), event = (SELECT facts FROM bigbrotr.event_facts(id = '{E1}')))"
        )
    };
    let coverage = |url: &str, method: &str, access: &str| {
        format!(
            "SELECT concat(toString(toInt64(t_from) - {C1}), ' ', toString(toInt64(t_to) - {C1}), ' ', toString(kinds), ' ', \
             toString(readings)) FROM bb.coverage(relay = '{url}', method = '{method}', access = '{access}') ORDER BY t_from"
        )
    };
    let stretch = |from: u64, to: u64, kinds: &str, readings: u64| {
        let of = |s: u64| i64::try_from(s).unwrap() - i64::try_from(C1).unwrap();
        format!("{} {} {kinds} {readings}", of(from), of(to))
    };
    let gone = |from: u16, to: u16| {
        format!(
            "SELECT concat(toString(relay), ' ', lower(hex(substring(id, 1, 2))), ' ', toString(ins), ' ', \
             toString((toUnixTimestamp64Milli(at) - {S0}) / {HOUR}), ' ', cause) AS line \
             FROM bigbrotr.gone_causes(a = 0, b = 18446744073709551615, i = '{}', j = '{}', d1 = {from}, d2 = {to}) \
             ORDER BY relay, id, at",
            "00".repeat(32),
            "ff".repeat(32)
        )
    };
    let every = "[(0,65535)]";
    let around = vec![stretch(FROM, TO, every, 1)];
    let lost = lines(&[
        "1 4040 20788 5 expired",
        "1 4141 20788 5 deleted",
        "1 4242 20788 5 deleted",
        "1 5050 20788 5 superseded",
        "1 e1e1 20788 5 unexplained",
        "1 e1e1 20788 12 unexplained",
        "4 4040 20788 5 expired",
        "4 e1e1 20788 5 unexplained",
        "12 4242 20788 5 unexplained",
    ]);
    let ms = |ms: i64| ms - S0;
    // the end of what the second reading of `never` can say
    let second = S0 / 1_000 + 3 * 3_600 + 1;
    vec![
        (
            format!(
                "SELECT proof FROM bb.presence_of(id = '{E1}', at = fromUnixTimestamp64Milli({AT}, 'UTC')) \
                 WHERE relay IN ({}) ORDER BY relay",
                hosts.join(", ")
            ),
            proofs.into_iter().map(|(_, proof)| proof).collect(),
        ),
        (
            moves("live"),
            vec![format!(
                "[('appeared',{F1},'live'),('vanished',{},'unexplained'),('appeared',{},'req'),('vanished',{},'unexplained')]",
                h(5, 0),
                h(9, 0),
                h(12, 0)
            )],
        ),
        // The alias said the same a second later, and is no change of the relay.
        (
            moves("twin"),
            vec![format!(
                "[('appeared',{},'req'),('vanished',{},'unexplained')]",
                F1 + 6_000,
                h(5, 0)
            )],
        ),
        (
            format!(
                "SELECT concat(relay, ' ', if(url = relay, '-', url), ' ', toString(seq), ' ', toString(change), ' ', method, ' ', \
                 access, ' ', ifNull(toString(import_id), '-'), ' ', toString(toUnixTimestamp64Milli(noticed_at) - {S0}), ' ', \
                 ifNull(toString(delay_ms), '-')) FROM bb.presence_changes_of(id = '{E1}') \
                 WHERE relay IN ('wss://live.example', 'wss://twin.example', 'wss://import.example') ORDER BY relay, url, seq"
            ),
            vec![
                format!("wss://import.example - 0 appeared import anon 1 {} -", ms(F1 + 11_000)),
                format!("wss://import.example - 1 vanished import anon 1 {} -", ms(h(6, 0))),
                format!("wss://live.example - 0 appeared live anon - {} 100000", ms(F1)),
                format!("wss://live.example - 1 vanished req anon - {} -", ms(h(5, 0))),
                format!("wss://live.example - 2 appeared req anon - {} -", ms(h(9, 0))),
                format!("wss://live.example - 3 vanished req anon - {} -", ms(h(12, 0))),
                format!("wss://twin.example ws://twin.example 0 appeared req anon - {} -", ms(F1 + 7_000)),
                format!("wss://twin.example ws://twin.example 1 vanished req anon - {} -", ms(h(5, 0))),
                format!("wss://twin.example - 0 appeared req anon - {} -", ms(F1 + 6_000)),
            ],
        ),
        (
            format!("SELECT ifNull(toString(delay_ms), 'none') FROM bb.presence_changes_of(id = '{E6}')"),
            lines(&["none"]),
        ),
        // The scan view has each change once, with its first day. The prune took one of E5.
        (
            "SELECT concat(toString(count()), ' ', toString(countIf(change = 'vanished'))) FROM bb.presence_change".to_owned(),
            lines(if is_pruned { &["41 13"] } else { &["42 13"] }),
        ),
        (
            format!(
                "SELECT concat(relay, ' ', toString(seq), ' ', toString(insert_day)) FROM bb.presence_change \
                 WHERE id = '{E1}' AND url = 'wss://live.example' AND created_at = {C1} ORDER BY seq"
            ),
            lines(&[
                "wss://live.example 0 2026-11-01",
                "wss://live.example 1 2026-12-01",
                "wss://live.example 2 2026-12-01",
                "wss://live.example 3 2026-12-01",
            ]),
        ),
        ("SELECT toString(count()) FROM bb.reading".to_owned(), lines(&["20"])),
        (
            format!(
                "SELECT concat(url, ' ', toString(relay_id), ' ', toString(method), ' ', toString(outcome), ' ', ifNull(reason, '-'), ' ', \
                 ifNull(toString(toInt64(reached) - {C1}), '-'), ' ', toString((toUnixTimestamp64Milli(ended_at) - {S0}) / {HOUR})) \
                 FROM bb.reading WHERE relay_id IN (7, 11, 19) ORDER BY relay_id"
            ),
            lines(&[
                "wss://refused.example 7 req refused auth-required 500 3",
                "wss://off.example 11 req complete - -1000 121",
                "wss://heard.example 19 live interrupted connection-lost - 1",
            ]),
        ),
        (coverage("wss://live.example", "req", "anon"), vec![stretch(FROM, TO, every, 3)]),
        // By either address, and what one of them was asked is of the relay.
        (coverage("wss://main.example", "req", "anon"), around.clone()),
        (coverage("ws://main.example", "req", "anon"), around.clone()),
        (coverage("wss://refused.example", "req", "anon"), vec![stretch(C1 + 500, TO, every, 1)]),
        (
            coverage("wss://kinds.example", "req", "anon"),
            vec![stretch(FROM, TO, "[(0,0),(2,65535)]", 1)],
        ),
        // Nothing of the seconds after it began.
        (coverage("wss://early.example", "req", "anon"), vec![stretch(FROM, C1 - 9, every, 1)]),
        (coverage("wss://unserved.example", "neg", "anon"), around),
        (coverage("wss://off.example", "req", "anon"), Vec::new()),
        (coverage("wss://live.example", "live", "anon"), Vec::new()),
        (coverage("wss://login.example", "req", "auth"), Vec::new()),
        (coverage("wss://nowhere.example", "req", "anon"), Vec::new()),
        // Each loss is of the day on which it came first, whichever days are asked.
        (gone(DEC, DEC), lost.clone()),
        (gone(1, u16::MAX), lost),
        (gone(DEC + 1, DEC + 1), Vec::new()),
        ("SELECT toString(off) FROM bigbrotr.off_days".to_owned(), lines(&["20793"])),
        // The prune ended before the second reading began, which so says all again.
        (
            "SELECT concat(toString(t_from), ' ', toString(t_to), ' ', toString(readings)) \
             FROM bb.coverage(relay = 'wss://never.example', method = 'req', access = 'anon') ORDER BY t_from"
                .to_owned(),
            if is_pruned {
                vec![format!("0 {second} 2")]
            } else {
                vec![format!("0 {OCT} 2"), format!("{NOV} {second} 2")]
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
                        "DELETE FROM presence_changes WHERE created_at = {C5} AND insert_day <= {DEC}"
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
            ["early", "heard", "live"].map(|r| format!("{r} unknown not_asked -")),
        );
        t.eq(
            on(&db, "unread", E1, AT).await,
            ["unread unknown not_asked -"],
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
                    "live unknown removed -",
                    "never absent - 3",
                    "twin served - -",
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
        format!("({at}, unhex('{id}'), 1, 'req', fromUnixTimestamp64Milli({seen}), {day}, {kind})")
    });
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, content, content_len, level, ins) VALUES {bodies}"
        ),
        format!("INSERT INTO id_index VALUES {locators}"),
        format!(
            "INSERT INTO presence_changes (created_at, id, relay, method, noticed_at, insert_day, kind) VALUES {changes}"
        ),
    ] {
        write(db, &sql).await;
    }
}

/// A complete reading of every kind and second by `relay`, that began at `at` ms and took a minute.
fn read_all(relay: u32, at: i64) -> String {
    format!(
        "INSERT INTO readings (relay, started_at, method, access, kinds, t_from, t_to, reached, ended_at, outcome, insert_day) \
         SELECT {relay}, fromUnixTimestamp64Milli({at}), 'req', 'anon', [(0, 65535)], 0, {}, 0, \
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
            "SELECT trim(concat(ifNull(reason, presence), ' ', JSONExtractRaw(proof, 'prune', 'id'), ' ', \
             JSONExtractString(proof, 'prune', 'what'))) \
             FROM bb.presence_of(id = '{}', at = '2100-01-01 00:00:00.000') ORDER BY relay",
            id_of(name)
        );
        (name, rows(db, &sql).await)
    });
    some_at_a_time(asked).await.into_iter().collect()
}

// Property: after each form of prune, an event whose copies it took is unknown with that prune as its proof, on the relay
// that had it and on the one that was read and did not have it, and every other event keeps its answers: the first second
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
        "INSERT INTO relays (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), (2, 'wss://b.example', 'clearnet', 2)",
    )
    .await;
    arrive(&db, &events, F1).await;
    for relay in [1, 2] {
        write(&db, &read_all(relay, S0)).await;
    }
    let both = |a: &str, b: &str| vec![a.to_owned(), b.to_owned()];
    let mut want: BTreeMap<_, _> = events
        .iter()
        .map(|e| (e.0, both("served", "absent")))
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
    let november = Action::Provenance {
        month: Month::parse("2024-11").unwrap(),
        since: History::LiveOnly,
        copies: Some(true),
    };
    let id = |name| Action::Id(EventId(bytes(&id_of(name))));
    let forms: [(Action, &str, &[&str]); 7] = [
        (november, "provenance", &["before_2020", "october"]),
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
    assert_eq!(words(&db, &events).await, want);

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
        want.insert(event.0, both("served", elsewhere));
        events.push(event);
        sent.push(event);
    }
    arrive(&db, &sent, ended + 1).await;
    for (name, ..) in &sent {
        want.get_mut(name).unwrap()[0] = "served".to_owned();
    }
    assert_eq!(words(&db, &events).await, want);

    // Read again, by the relay that never had one. The body of `author_future` went with the day on which it came, so for
    // the record it is there from its date on, and that is still to come.
    write(&db, &read_all(2, ended + 5_000)).await;
    for (_, on) in want
        .iter_mut()
        .filter(|(name, _)| **name != "author_future")
    {
        on[1] = "absent".to_owned();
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
    let at = "at = '2100-01-01 00:00:00.000'";
    let id = |n: u64| format!("lower(hex(SHA256('{n}')))");
    let mut ids = Vec::new();
    for n in [0, 1, 99_999, 100_000, 200_000] {
        ids.extend(rows(&db, &format!("SELECT {}", id(n))).await);
    }
    for sql in [
        "INSERT INTO relays (id, url, network, host) SELECT number + 1, concat('wss://r', toString(number + 1), '.example'), 'clearnet', number + 1 \
         FROM numbers(20001)"
            .to_owned(),
        // One second with 200,001 events of kind 30023, each with a `d` tag of its own, on 5 relays each.
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
             SELECT 30023, unhex('{PA}'), {C1}, SHA256(toString(number)), [['d', toString(number)]], 1, 'full', 20758 FROM numbers(200001)"
        ),
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events".to_owned(),
        "INSERT INTO current SELECT kind, pubkey, tags[1][2], (created_at, bitNot(id)), 1 FROM events".to_owned(),
        "INSERT INTO derived_state (tbl, done_ins, state, updated) VALUES ('current', 20758, 'ok', now64(3))".to_owned(),
        format!(
            "INSERT INTO presence_changes (created_at, id, relay, method, noticed_at, insert_day, kind) \
             SELECT {C1}, SHA256(toString(number % 200000)), 1 + intDiv(number, 200000), 'req', fromUnixTimestamp64Milli({F1}), 20758, 30023 \
             FROM numbers(1000000)"
        ),
        // The last event is on every relay but one, which was read, and one of them lost it.
        format!(
            "INSERT INTO presence_changes (created_at, id, relay, method, noticed_at, insert_day, kind) \
             SELECT {C1}, SHA256('200000'), number + 1, 'req', fromUnixTimestamp64Milli({F1}), 20758, 30023 FROM numbers(20000)"
        ),
        format!(
            "INSERT INTO presence_changes (created_at, id, relay, seq, method, noticed_at, insert_day, kind) \
             VALUES ({C1}, SHA256('200000'), 20000, 1, 'req', fromUnixTimestamp64Milli({S0}), {DEC}, 30023)"
        ),
        "INSERT INTO readings (relay, started_at, method, access, kinds, t_from, t_to, reached, ended_at, outcome, insert_day) \
         SELECT if(number < 300000, 2, 7), toDateTime64('2026-11-02 00:00:00', 3, 'UTC') + number, 'req', 'anon', [(0, 65535)], 0, 1793577600, 0, \
           toDateTime64('2026-11-02 00:00:01', 3, 'UTC') + number, 'complete', 20759 + intDiv(number, 86400) FROM numbers(300001)"
            .to_owned(),
        read_all(20_001, S0),
    ] {
        write(&db, &sql).await;
    }
    let of_one = |relay: u32, id: &str| {
        format!(
            "SELECT concat(presence, ' ', ifNull(reason, '-')) FROM bb.presence(relay = 'wss://r{relay}.example', id = '{id}', {at})"
        )
    };
    let (got, read) = cost(&db, &of_one(1, &ids[0]), "one").await;
    assert_eq!(got, ["served -"]);
    // the registry of 20,001 relays more than once, and some granules of the others
    assert!(read < 150_000, "one relay: {read} rows");
    let (got, read) = cost(&db, &of_one(7, &ids[0]), "missed").await;
    assert_eq!(got, ["absent -"]);
    assert!(read < 150_000, "a relay without it: {read} rows");
    let changes = format!(
        "SELECT toString(count()) FROM bb.presence_changes_of(id = '{}')",
        ids[0]
    );
    let (got, read) = cost(&db, &changes, "changes").await;
    assert_eq!(got, ["5"]);
    assert!(read < 100_000, "its changes: {read} rows");
    let everywhere = format!(
        "SELECT concat(presence, ' ', ifNull(cause, '-'), ' ', toString(count())) AS line FROM bb.presence_of(id = '{}', {at}) \
         GROUP BY ALL ORDER BY line",
        ids[4]
    );
    assert_eq!(
        rows(&db, &everywhere).await,
        ["absent - 1", "absent unexplained 1", "served - 19999"]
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
                 ['presence_changes'], 'done', 1, 1, toDateTime64('2099-01-01 00:00:00', 3, 'UTC')"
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
    let removed = "unknown removed";
    assert_eq!(
        got,
        [removed, removed, "absent -", "absent -", removed, removed]
    );
}
