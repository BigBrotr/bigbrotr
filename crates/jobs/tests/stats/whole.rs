//! The tables of lists that a day changes for its authors alone (docs/spec/statistics.md#changed-authors).

use bigbrotr_core::PubKey;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_store::ops::prune::{self, Action, Poorer};

use crate::graph::open;
use crate::rebuild::{prune_before, rig as whole_rig, rows, trigger};
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, after, hex32};

const LISTS: [&str; 2] = ["list_span", "write_relay_span"];

/// The numbers of splitmix64 from `seed`, so each run of a test writes the same versions.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

/// `n` versions of the lists of five authors that enter on the insert day `day`: with a few keys or relays, at times of
/// two months in no order, some at one second and some dated more than a day after they came, one of six at `meta`.
fn versions(numbers: &mut Numbers, day: i32, n: u64) -> Vec<Ev> {
    let arrived = u64::try_from(day).unwrap() * DAY;
    (0..n)
        .map(|i| {
            let author = hex32(u8::try_from(numbers.below(5) * 60).unwrap(), 1);
            let kind = [3, 10_000, 10_002][usize::try_from(numbers.below(3)).unwrap()];
            let at = match numbers.below(8) {
                0 => arrived + 3 * DAY,
                1 => T - 7 * DAY,
                2 => T - 50 * DAY,
                _ => arrived - numbers.below(40 * 24) * 3_600,
            };
            let id = hex32(
                u8::try_from(numbers.below(256)).unwrap(),
                u64::try_from(day).unwrap() * 1_000 + i,
            );
            let mut event = Ev::new(kind, &author, at, &id, day).arrives(arrived + i);
            for _ in 0..numbers.below(5) {
                event = if kind == 10_002 {
                    let url = [A, B, ALIAS][usize::try_from(numbers.below(3)).unwrap()];
                    let marker = ["", "read", "write"][usize::try_from(numbers.below(3)).unwrap()];
                    event.tag(&["r", url, marker])
                } else {
                    event.tag(&["p", &hex32(0xb0, numbers.below(4))])
                };
            }
            if numbers.below(6) == 0 {
                event = event.level("meta");
            }
            event
        })
        .collect()
}

/// Rebuilds the two tables, which hold the same rows before and after it.
async fn equals_a_rebuild(rig: &Rig, day: i32) {
    let of_days = [rows(rig, LISTS[0]).await, rows(rig, LISTS[1]).await];
    let ran = rebuild::run(rig.job(), &LISTS, Removed::Keep, after(day), ONE).await;
    let failed = ran.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    for (table, of_days) in LISTS.into_iter().zip(of_days) {
        assert_eq!(of_days, rows(rig, table).await, "{table} on the day {day}");
    }
}

// Property: a day reads the lists of the authors with a new version alone, and after each day the two tables equal a
// rebuild from every version: with versions in a random order, late ones between two older ones, two of one second, a
// date in the future, lists at `meta`, and an author whose every version is new. A prune of a month leaves of it the newest
// list of an author alone; the rebuild that it queues takes the others out of `list_span`; `write_relay_span` keeps them and
// needs none; and the days after it go on right. Source of truth: the rebuild, whose rows
// `graph::follow_span_equals_direct` and `authors::relay_list_equals_direct` compare with the record.
#[tokio::test]
async fn changed_authors_equals_rebuild() {
    let rig = Rig::new().await;
    let mut numbers = Numbers(2_675);
    for day in D..D + 4 {
        rig.write(&versions(&mut numbers, day, 14)).await;
        rig.run(day).await;
        equals_a_rebuild(&rig, day).await;
    }
    let spans = "SELECT countIf(t_to = t_from) > 0, countIf(target != toFixedString('', 32)) > 20 FROM list_span FINAL";
    assert_eq!(
        rig.read(spans).await,
        ["1 1"],
        "the versions meet the cases"
    );

    let before = [rows(&rig, LISTS[0]).await, rows(&rig, LISTS[1]).await];
    prune_before(&rig, "2026-11").await;
    let left = "SELECT count() - uniqExact(pubkey) FROM events WHERE kind = 10002 AND created_at < 1793491200";
    assert_eq!(rig.read(left).await, ["0"]);
    let gone =
        "SELECT countIf(t_from < 1793491200) > 0 FROM write_relay_span FINAL WHERE url != ''";
    assert_eq!(rig.read(gone).await, ["1"]);
    let ended = trigger(&rig, D + 3).await.unwrap().ended;
    let rebuilt = |table: &str| ended.iter().any(|ended| ended.table == table);
    assert_eq!(LISTS.map(rebuilt), [true, false], "{ended:?}");
    assert_ne!(rows(&rig, LISTS[0]).await, before[0]);
    assert_eq!(rows(&rig, LISTS[1]).await, before[1]);
    for day in [D + 4, D + 5] {
        rig.write(&versions(&mut numbers, day, 14)).await;
        rig.run(day).await;
        equals_a_rebuild(&rig, day).await;
    }
}

// Property: a version competes when it is dated at most 86,400 s after its arrival, to the second, whatever its insert
// day: with the arrival of a relay, with an earlier one that an import brought on the same day, however old, and with
// none, when the end of the insert day counts. A later import moves no arrival. So it is on the day of the version, on a
// later day of its author, and in a rebuild. A day reads no row of the record for it, so the rows that it reads do not
// grow with the months before it. Source of truth: the times written here and docs/spec/data.md#current-state.
#[tokio::test]
async fn a_day_reads_no_sighting_for_its_lists() {
    let rig = Rig::new().await;
    let start = |day: i32| u64::try_from(day).unwrap() * DAY;
    let (came, end) = (start(D) + 1_000, start(D + 1));
    let imported = came - 30 * DAY;
    let mut expected = Vec::new();
    let mut lists = Vec::new();
    let mut next = Vec::new();
    for (k, kind) in [(0, 3), (1, 10_002)] {
        for (n, (arrival, limit)) in [(came, came), (imported, imported), (0, end)]
            .into_iter()
            .enumerate()
        {
            let author = hex32(0x20 * u8::try_from(n).unwrap() + k, 1);
            let id = |m: u64| hex32(0x40 + k, 10 * u64::try_from(n).unwrap() + m);
            for (m, at) in [(1, limit + DAY), (2, limit + DAY + 1)] {
                let list = Ev::new(kind, &author, at, &id(m), D);
                lists.push(match arrival {
                    0 => list.unseen(),
                    // the second relay, on the same insert day
                    _ => list.arrives(came).seen(2, "import", arrival, D),
                });
            }
            expected.push(format!("{author} {}", id(1)));
            // The author comes again on the next day, and with it an import of an older sighting.
            next.push(Ev::new(kind, &author, limit, &id(3), D + 1).seen(
                2,
                "import",
                imported,
                D + 1,
            ));
        }
    }
    let versions = async || {
        let sql = "SELECT lower(hex(author)), lower(hex(list)) FROM list_span FINAL \
                   WHERE target = toFixedString('', 32) AND ins = {day} UNION ALL \
                   SELECT lower(hex(pubkey)), lower(hex(list)) FROM write_relay_span FINAL \
                   WHERE url = '' AND ins = {day}";
        let mut rows = rig.read(&sql.replace("{day}", &D.to_string())).await;
        rows.sort();
        rows
    };
    expected.sort();
    rig.write(&lists).await;
    rig.run(D).await;
    assert_eq!(versions().await, expected);
    rig.write(&next).await;
    rig.run(D + 1).await;
    assert_eq!(versions().await, expected);
    let read = "SELECT toString(arrayFilter(p -> match(p, '[.](events|sightings)[.]'), partitions)) FROM system.query_log \
                WHERE type = 'QueryFinish' AND current_database = ? \
                  AND match(query_id, '^bulk:[^:]+:list_versions[.][0-9a-f]{16}$')";
    let read: Vec<String> = rig.db.query_log(read, 4).await;
    assert!(read.iter().all(|partitions| partitions == "[]"), "{read:?}");
    equals_a_rebuild(&rig, D + 1).await;
    assert_eq!(versions().await, expected);
}

// Property: the differences of many days add up to the table of a rebuild: runs of one to three days, with no rebuild
// between them. Source of truth: a rebuild on another database, from the same versions.
#[tokio::test]
async fn days_add_up_to_a_rebuild() {
    let (days, whole) = tokio::join!(Rig::new(), Rig::new());
    let mut numbers = Numbers(77);
    let mut first = D;
    while first < D + 10 {
        let last = first + i32::try_from(numbers.below(3)).unwrap();
        for day in first..=last {
            let new = versions(&mut numbers, day, 14);
            days.write(&new).await;
            whole.write(&new).await;
        }
        days.run(last).await;
        first = last + 1;
    }
    let run = Box::pin(rebuild::run(
        whole.job(),
        &LISTS,
        Removed::Keep,
        after(first - 1),
        ONE,
    ));
    let ran = whole.beside_collect(run).await.unwrap().unwrap();
    assert!(ran.failed.is_empty(), "{:?}", ran.failed);
    for table in LISTS {
        assert_eq!(
            rows(&days, table).await,
            rows(&whole, table).await,
            "{table}"
        );
    }
    let gone = "SELECT countIf(gone = 1) > 0 FROM list_span";
    assert_eq!(days.read(gone).await, ["1"], "a late version moved a span");
}

/// The current follows are those that a rebuild gives.
async fn follows_stand(rig: &Rig, day: i32) {
    let follows = rig.read(&open(3)).await;
    assert!(!follows.is_empty());
    let run = Box::pin(rebuild::run(
        rig.job(),
        &LISTS,
        Removed::Keep,
        after(day),
        ONE,
    ));
    rig.beside_collect(run).await.unwrap().unwrap();
    assert_eq!(rig.read(&open(3)).await, follows);
}

// Property: a list that an import left at `meta` and a refetch brought in full, with no raise in `config_log`, has its
// keys after the rebuild that the end of the refetch asks for, also those that the next list of the author names again.
// Source of truth: the two lists written here, and a rebuild.
#[tokio::test]
async fn a_refetched_list_has_its_keys() {
    let rig = whole_rig().await;
    let author = hex32(0xa1, 1);
    let to = |n: u64| hex32(0xb1, n);
    let list = Ev::new(3, &author, T, &hex32(1, 1), D);
    rig.write(&[list.clone().level("meta")]).await;
    rig.run(D).await;
    rig.write(&[list.tag(&["p", &to(1)]).tag(&["p", &to(2)]).unseen()])
        .await;
    rig.pg(
        "INSERT INTO job (name, state, started, ended) VALUES ('refetch:3', 'done', now(), now())",
    )
    .await;
    let ended = trigger(&rig, D).await.unwrap().ended;
    assert!(ended.iter().any(|ended| ended.table == "list_span"));
    assert_eq!(rig.read(&open(3)).await.len(), 2);

    let next = Ev::new(3, &author, T + DAY, &hex32(1, 2), D + 1);
    rig.write(&[next.tag(&["p", &to(1)]).tag(&["p", &to(3)])])
        .await;
    rig.run(D + 1).await;
    let edges = [1, 3].map(|n| format!("{author} {}", to(n)));
    assert_eq!(rig.read(&open(3)).await, edges);
    follows_stand(&rig, D + 1).await;
}

// Property: a prune that takes only sightings asks for a rebuild too, and until it has run no day goes into a table of
// lists: a list dated more than a day after it came does not compete, and does once its arrival is only its insert day.
// The lists after it close the right one. The removal of an author with no event asks for none. Source of truth: the
// lists written here, and a rebuild.
#[tokio::test]
async fn a_prune_of_sightings_rebuilds_the_lists() {
    let rig = whole_rig().await;
    rig.db.make_views().await;
    let author = hex32(0xa1, 1);
    let list = |at: u64, n: u64, day: i32| {
        Ev::new(3, &author, at, &hex32(1, n), day).tag(&["p", &hex32(0xb1, n)])
    };
    let ahead = list(T + 36 * 3_600, 2, D).arrives(T + 6 * 3_600);
    rig.write(&[list(T, 1, D), ahead]).await;
    rig.run(D).await;
    let edge = |n: u64| [format!("{author} {}", hex32(0xb1, n))];
    assert_eq!(rig.read(&open(3)).await, edge(1));
    rig.ch("INSERT INTO prune_log VALUES (7, now64(3), 'provenance', '[202612]', ['sightings'], 'done', 3, 0, now64(3))")
        .await;
    rig.ch("ALTER TABLE sightings DROP PARTITION ID '202612'")
        .await;
    rig.run(D + 1).await;
    let stands = rig.checkpoints().await;
    let of = |table: &str| stands.iter().find(|row| row.0 == table).unwrap().1;
    assert_eq!(
        (of("list_span"), of("write_relay_span"), of("current")),
        (D, D, D + 1)
    );
    let ended = trigger(&rig, D + 1).await.unwrap().ended;
    assert!(ended.iter().any(|ended| ended.table == "list_span"));
    rig.write(&[list(T + 3 * DAY, 3, D + 3)]).await;
    rig.run(D + 3).await;
    assert_eq!(rig.read(&open(3)).await, edge(3));
    follows_stand(&rig, D + 3).await;

    let stranger = Action::Author(PubKey([0xee; 32]));
    let name = stranger.name();
    let doc = prune::apply(rig.db.store(), stranger, Some(&name), false).await;
    assert!(doc.unwrap().id.is_some());
    assert!(trigger(&rig, D + 3).await.is_none());
}

// Property: a list that `prune --marked --to meta` lowered asks for a rebuild, after which its keys follow nobody, and
// the next list of the author counts from there; at `lean`, where every tag stays, no rebuild is asked for and the keys
// stand. Source of truth: the lists written here, docs/spec/data.md#marked-level, and a rebuild.
#[tokio::test]
async fn a_lowered_list_rebuilds_the_lists() {
    let rig = whole_rig().await;
    let author = hex32(0xa1, 1);
    let list = |at: u64, n: u64, day: i32| {
        Ev::new(3, &author, at, &hex32(1, n), day).tag(&["p", &hex32(0xb1, n)])
    };
    let edge = |n: u64| [format!("{author} {}", hex32(0xb1, n))];
    let first = list(T, 1, D);
    let id = hex::decode(&first.id).unwrap().try_into().unwrap();
    rig.write(&[first]).await;
    rig.run(D).await;
    for (n, to, name) in [(7, Poorer::Lean, "lean"), (8, Poorer::Meta, "meta")] {
        rig.db.lower_to(&[bigbrotr_core::EventId(id)], to).await;
        rig.ch(&format!(
            "INSERT INTO prune_log VALUES ({n}, now64(3), 'level', '{{\"marked\":true,\"to\":\"{name}\"}}', ['events'], \
             'done', 3, 1, now64(3))"
        ))
        .await;
        let ended = trigger(&rig, D).await.map(|run| run.ended);
        let rebuilt = ended.is_some_and(|all| all.iter().any(|ended| ended.table == "list_span"));
        assert_eq!(rebuilt, name == "meta");
        let edges = rig.read(&open(3)).await;
        assert_eq!(edges, if rebuilt { vec![] } else { edge(1).to_vec() });
    }
    rig.write(&[list(T + DAY, 2, D + 1)]).await;
    rig.run(D + 1).await;
    assert_eq!(rig.read(&open(3)).await, edge(2));
    follows_stand(&rig, D + 1).await;
}
