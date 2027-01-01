//! What a client gets of the replaceable and addressable kinds: the current version of each author and address, whatever
//! arrived since the last closed day.

use std::cmp::Reverse;
use std::collections::HashMap;

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::sync::set_of;
use super::{Client, common, start, trust};
use crate::record::fixture::{id_of, quote};
use crate::record::{ALL, INS, acknowledge, database, done, rebuild, rebuild_day, run};

/// The last closed day, and the first second of the day after it, 2026-12-01.
const CLOSED: i32 = INS;
const TODAY: u64 = 1_796_083_200;
const KINDS: [u16; 2] = [0, 30_023];

#[derive(Clone)]
struct Version {
    id: String,
    author: String,
    kind: u16,
    d: &'static str,
    at: u64,
    level: &'static str,
    insert_day: i32,
    /// The value of its tag `t`.
    t: &'static str,
}

impl Version {
    /// No relay dates an event more than a day ahead of its arrival, but its author can.
    fn competes(&self) -> bool {
        self.at <= self.seen() + 86_400
    }

    /// Unix seconds.
    fn seen(&self) -> u64 {
        u64::try_from(self.insert_day).unwrap() * 86_400 + 3_600
    }

    fn tags(&self) -> Vec<[&str; 2]> {
        let d = (self.kind != 0 && self.kind != 1).then_some(["d", self.d]);
        d.into_iter().chain([["t", self.t]]).collect()
    }
}

fn author(n: usize) -> String {
    format!("{:02x}", n * 16 + n).repeat(32)
}

/// The versions of ten authors, for a kind with one version for each author and one with addresses. Those of the closed day
/// have `t` = `old`, the later ones `new`.
fn versions() -> Vec<Version> {
    let mut all: Vec<Version> = Vec::new();
    for kind in KINDS {
        let mut add = |n: usize, at: u64, insert_day: i32, level: &'static str| {
            all.push(Version {
                id: id_of(all.len()),
                author: author(n),
                kind,
                d: "a",
                at,
                level,
                insert_day,
                t: if insert_day == CLOSED { "old" } else { "new" },
            });
        };
        for (n, at) in (1..=9).zip(TODAY - 1_000..) {
            add(n, at, CLOSED, "full");
        }
        // three more of one author, and two of one second
        for at in [100, 200, 300] {
            add(1, TODAY + at, CLOSED + 1, "full");
        }
        add(3, TODAY + 150, CLOSED + 1, "full");
        add(3, TODAY + 150, CLOSED + 1, "full");
        // the current one is stored without its content
        add(4, TODAY + 250, CLOSED + 1, "meta");
        // two days ahead
        add(6, TODAY + 200_000, CLOSED + 1, "full");
        // it came late
        add(9, TODAY - 50_000, CLOSED + 1, "full");
        add(10, TODAY + 50, CLOSED + 1, "full");
    }
    for (n, before) in (1..=10).zip(1..) {
        let of = |kind: u16, d, at| Version {
            id: id_of(100 + n + usize::from(kind) % 100),
            author: author(n),
            kind,
            d,
            at,
            level: "full",
            insert_day: CLOSED,
            t: "old",
        };
        all.push(of(1, "", TODAY - before));
        all.push(of(30_023, "b", TODAY - 200 - before));
    }
    all
}

async fn insert(db: &TempDb, versions: &[Version]) {
    let rows = versions.iter().map(|v| {
        let tags = v
            .tags()
            .into_iter()
            .filter(|t| v.level == "full" || t[0] == "d");
        let tags: Vec<String> = tags
            .map(|[name, value]| format!("[{}, {}]", quote(name), quote(value)))
            .collect();
        format!(
            "({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('00', 64)), [{}], '', 0, '{}', {})",
            v.kind,
            v.author,
            v.at,
            v.id,
            tags.join(", "),
            v.level,
            v.insert_day
        )
    });
    let rows: Vec<String> = rows.collect();
    let columns =
        "kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day";
    run(
        db,
        &format!("INSERT INTO events ({columns}) VALUES {}", rows.join(", ")),
    )
    .await;
    let seen = versions.iter().map(|v| {
        format!(
            "({}, unhex('{}'), 1, 'live', 0, {}, {}, {})",
            v.at,
            v.id,
            v.seen(),
            v.insert_day,
            v.kind
        )
    });
    let seen: Vec<String> = seen.collect();
    let columns = "created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind";
    run(
        db,
        &format!(
            "INSERT INTO copy_changes ({columns}) VALUES {}",
            seen.join(", ")
        ),
    )
    .await;
}

/// The record of `versions`, and the table `current` as the job of the closed day leaves it.
async fn world(versions: &[Version]) -> TempDb {
    let db = database().await;
    insert(&db, versions).await;
    for day in [CLOSED, CLOSED + 1] {
        rebuild_day(&db, &ALL, day).await;
    }
    run(
        &db,
        &format!(
            "INSERT INTO current SELECT kind, pubkey, if(kind = 0, '', arrayFirst(t -> t[1] = 'd', tags)[2]) AS d, \
             max((created_at, bitNot(id))), count() FROM events WHERE insert_day = {CLOSED} AND kind != 1 GROUP BY kind, pubkey, d"
        ),
    )
    .await;
    done(&db, "current", CLOSED, "ok").await;
    db
}

/// The current versions and the notes of `versions`, newest first.
fn current(versions: &[Version]) -> Vec<Version> {
    let mut of: HashMap<(u16, &str, &str), &Version> = HashMap::new();
    let mut stand: Vec<Version> = Vec::new();
    for v in versions.iter().filter(|v| v.competes()) {
        if v.kind == 1 {
            stand.push(v.clone());
            continue;
        }
        let best = of.entry((v.kind, &v.author, v.d)).or_insert(v);
        if (v.at, Reverse(&v.id)) > (best.at, Reverse(&best.id)) {
            *best = v;
        }
    }
    stand.extend(of.into_values().cloned());
    stand.retain(|v| v.level == "full");
    stand.sort_by(|a, b| (Reverse(a.at), &a.id).cmp(&(Reverse(b.at), &b.id)));
    stand
}

// Property: a `REQ` gives the current version of each author and address alone, so none takes the place of another in its
// `limit`; `COUNT` and a NIP-77 session say the same set. Current is the newest one that arrived until now: at equal
// seconds the one with the lowest id, never one dated ahead, also where it is stored without its content, which leaves
// nothing to serve, or where its author asked for its deletion. A version that another one has replaced is not there for
// any filter that it meets: its id, its tag, its date. Source of truth: NIP-01 and docs/spec/data.md#current-state, by the
// rows written here.
#[tokio::test(flavor = "multi_thread")]
async fn one_version_of_each_author() {
    let versions = versions();
    let db = world(&versions).await;
    let of_five = |v: &&Version| v.author == author(5) && v.kind == 0;
    let deleted = versions.iter().find(of_five).unwrap();
    run(
        &db,
        &format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'e', unhex('{}'), unhex('{}'), '', 1900000000",
            deleted.id, deleted.author
        ),
    )
    .await;
    let stand = current(&versions);
    let authors: Vec<String> = (1..=10).map(author).collect();
    let ids: Vec<&str> = versions.iter().map(|v| v.id.as_str()).collect();
    let mut cases: Vec<(Value, Vec<String>)> = Vec::new();
    let mut add = |filter: Value, is_met: &dyn Fn(&Version) -> bool| {
        let want = stand.iter().filter(|v| is_met(v)).map(|v| v.id.clone());
        cases.push((filter, want.collect()));
    };
    for kind in KINDS {
        let is_kind = |v: &Version| v.kind == kind;
        add(json!({ "authors": authors, "kinds": [kind] }), &is_kind);
        add(json!({ "kinds": [kind] }), &is_kind);
        add(
            json!({ "authors": authors, "kinds": [kind], "until": TODAY - 1 }),
            &|v| is_kind(v) && v.at < TODAY,
        );
        add(
            json!({ "authors": authors, "kinds": [kind], "since": TODAY }),
            &|v| is_kind(v) && v.at >= TODAY,
        );
        add(
            json!({ "authors": authors, "kinds": [kind], "#t": ["old"] }),
            &|v| is_kind(v) && v.t == "old",
        );
        add(json!({ "kinds": [kind], "#t": ["new"] }), &|v| {
            is_kind(v) && v.t == "new"
        });
        add(json!({ "ids": ids, "kinds": [kind] }), &is_kind);
    }
    add(json!({ "authors": authors }), &|_| true);
    add(
        json!({ "authors": [author(1), author(3)], "kinds": [0, 1, 30_023] }),
        &|v| [author(1), author(3)].contains(&v.author),
    );
    add(json!({ "ids": ids }), &|_| true);
    add(
        json!({ "ids": ids, "authors": [author(1), author(9)] }),
        &|v| [author(1), author(9)].contains(&v.author),
    );
    add(json!({ "#d": ["a"] }), &|v| v.kind == 30_023 && v.d == "a");
    add(
        json!({ "authors": authors, "kinds": [30_023], "#d": ["a"] }),
        &|v| v.kind == 30_023 && v.d == "a",
    );

    let addr = start(common::limited(&db, common::HOUR, trust()).await).await;
    let mut wrong = Vec::new();
    // each connection is inside the messages that a client may send at once
    for (n, cases) in cases.chunks(4).enumerate() {
        let address = format!("203.0.113.{n}");
        let from = [("x-forwarded-for", address.as_str())];
        let mut client = Client::with(addr, &from).await.unwrap();
        for (filter, want) in cases {
            assert!(!want.is_empty(), "{filter}");
            for limit in [2, 5, 500] {
                let mut filter = filter.clone();
                filter["limit"] = json!(limit);
                let (got, _) = client.req(std::slice::from_ref(&filter)).await;
                let want = &want[..want.len().min(limit)];
                if got != want {
                    wrong.push(format!("REQ {filter}: {got:?}, not {want:?}"));
                }
            }
            let count = client.count(std::slice::from_ref(filter)).await;
            if count[2] != json!({ "count": want.len() }) {
                wrong.push(format!("COUNT {filter}: {count}, not {}", want.len()));
            }
            let mut want = want.clone();
            want.sort();
            let set = set_of(&mut client, filter).await;
            if set != want {
                wrong.push(format!(
                    "NEG {filter}: {} ids, not {}",
                    set.len(),
                    want.len()
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} answers:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

// Property: a client gets the current version of each author also while the table of them lacks rows, as after the engine set a
// broken part aside: its state is not `ok` until the rebuild. Source of truth: the versions written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_that_lost_rows_hides_nobody() {
    let versions = versions();
    let db = world(&versions).await;
    run(&db, "TRUNCATE TABLE current").await;
    done(&db, "current", CLOSED, "rebuilding").await;
    let authors: Vec<String> = (1..=10).map(author).collect();
    let mut client = Client::open(start(common::app(&db).await).await).await;
    for kind in KINDS {
        let of_kind = current(&versions).into_iter().filter(|v| v.kind == kind);
        let want: Vec<String> = of_kind.map(|v| v.id).collect();
        for filter in [
            json!({ "authors": authors, "kinds": [kind] }),
            json!({ "kinds": [kind] }),
        ] {
            let (got, _) = client.req(std::slice::from_ref(&filter)).await;
            assert_eq!(got, want, "{filter}");
        }
    }
}

// Property: while an epoch is open, the version that it stores is the current one, or the author has none in the answer; the
// one that it replaces is never given for it. Source of truth: docs/spec/flow.md#epoch (a body is stored before its row in
// a locator, and that before the acknowledgement), the rows written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_is_being_stored_replaces_the_old_one() {
    const EPOCH: u64 = TODAY * 1_000 + 700_000;
    let versions = versions();
    let db = world(&versions).await;
    let late: Vec<Version> = KINDS
        .iter()
        .enumerate()
        .map(|(i, kind)| Version {
            id: id_of(200 + i),
            author: author(7),
            kind: *kind,
            d: "a",
            at: TODAY + 700,
            level: "full",
            insert_day: CLOSED + 1,
            t: "old",
        })
        .collect();
    let old: Vec<&str> = versions
        .iter()
        .filter(|v| v.author == author(7) && v.kind != 1 && v.d == "a")
        .map(|v| v.id.as_str())
        .collect();
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch (epoch, writer) VALUES ({EPOCH}, 'live')"
        ))
        .await
        .unwrap();
    for v in &late {
        run(
            &db,
            &format!(
                "INSERT INTO by_arrival SELECT {EPOCH}, substring(unhex('{}'), 1, 8), {}, {}, substring(unhex('{}'), 1, 4)",
                v.id, v.kind, v.at, v.author
            ),
        )
        .await;
    }
    insert(&db, &late).await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    for is_open in [true, false] {
        for (kind, late) in KINDS.iter().zip(&late) {
            let named = json!({ "authors": [author(7)], "kinds": [kind], "#t": ["old"], "until": TODAY + 700 });
            let (got, _) = client.req(std::slice::from_ref(&named)).await;
            assert!(
                !got.contains(&old[usize::from(*kind != 0)].to_owned()),
                "{named}"
            );
            for filter in [
                json!({ "authors": [author(7)], "kinds": [kind] }),
                json!({ "kinds": [kind] }),
                json!({ "authors": [author(7)] }),
                json!({ "ids": old }),
            ] {
                let (got, _) = client.req(std::slice::from_ref(&filter)).await;
                assert!(
                    !got.iter().any(|id| old.contains(&id.as_str())),
                    "{is_open} {filter}: {got:?}"
                );
                if !is_open && filter.get("ids").is_none() {
                    assert!(got.contains(&late.id), "{filter}: {got:?}");
                }
            }
        }
        rebuild_day(&db, &ALL, CLOSED + 1).await;
        acknowledge(&db, &[EPOCH]).await;
    }
}

// Property: the profiles of the people that somebody follows cost three statements for 100 of them as for one, whether they
// changed today or years ago: the last closed day, the current versions, the bodies. Source of truth: the log of the
// engine, and the versions of this test, whose last one of each author is the newest.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_people_takes_the_statements_of_one() {
    const PEOPLE: usize = 100;
    const MONTHS: usize = 24;
    let db = database().await;
    let of = |rows: usize, at: &str, insert_day: i32| {
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 0, unhex(repeat(hex(toUInt8(number % {PEOPLE} + 1)), 32)), {at}, \
                    SHA256(concat('{insert_day} ', toString(number))), unhex(repeat('00', 64)), [], '{{}}', 2, 'full', {insert_day} \
             FROM numbers({rows})"
        )
    };
    let months = format!("{TODAY} - 3600 - intDiv(number, {PEOPLE}) * 2592000");
    run(&db, &of(PEOPLE * MONTHS, &months, CLOSED)).await;
    run(
        &db,
        "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), count() FROM events \
         GROUP BY kind, pubkey",
    )
    .await;
    done(&db, "current", CLOSED, "ok").await;
    run(
        &db,
        &of(PEOPLE / 3, &format!("{TODAY} + number"), CLOSED + 1),
    )
    .await;
    rebuild(&db, &ALL).await;
    let newest: HashMap<String, String> = db
        .clickhouse()
        .query("SELECT lower(hex(pubkey)), lower(hex(argMax(id, created_at))) FROM events GROUP BY pubkey")
        .fetch_all::<(String, String)>()
        .await
        .unwrap()
        .into_iter()
        .collect();

    let mut client = Client::open(start(common::app(&db).await).await).await;
    let reader = db.reader().await;
    let of_reader = format!(
        "SELECT query FROM system.query_log WHERE current_database = ? AND user = '{reader}' AND type = 'QueryFinish'"
    );
    let mut statements = Vec::new();
    // the first one is for what a new serve reads once
    for n in [1, 1, 10, PEOPLE] {
        let before = db.query_log::<String>(&of_reader, 0).await.len();
        let people: Vec<String> = (1..=n).map(|n| format!("{n:02x}").repeat(32)).collect();
        let filter = json!({ "authors": people, "kinds": [0], "limit": 500 });
        let (mut got, _) = client.req(&[filter]).await;
        let mut want: Vec<String> = people.iter().map(|key| newest[key].clone()).collect();
        got.sort();
        want.sort();
        assert_eq!(got, want);
        statements.push(
            db.query_log::<String>(&of_reader, 0)
                .await
                .split_off(before),
        );
    }
    let n: Vec<usize> = statements[1..].iter().map(Vec::len).collect();
    assert_eq!(n, [3; 3], "{statements:#?}");
}
