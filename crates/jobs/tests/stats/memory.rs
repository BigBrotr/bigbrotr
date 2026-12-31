//! The memory of maintain (docs/spec/config.md#shares): its jobs leave their data in the engines, so one part of the
//! memory is enough at every size of the record. Each test runs jobs on a record whose rows, brought home, pass what the
//! jobs may hold, and reads the most that its process ever held: nextest runs a test in a process of its own, so these
//! are the jobs and a small rig.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;

use bigbrotr_core::PubKey;
use bigbrotr_core::rank::Stop;
use bigbrotr_jobs::graph::{self, Outcome, View};
use bigbrotr_jobs::io::keep::{self, Keep, Limit};
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::ops::prune::{self, Action, History, Month};

use crate::rebuild::{MONTHLY, OF_AUTHORS, rig as whole_rig, trigger};
use crate::rig::{D, DAY, Rig, T, TABLES, after};

/// The record of a test is this many times smaller than one whose rows pass the part of maintain, and so is what the
/// jobs may hold.
const SMALLER: u64 = 4;

/// K at `memory = "3GB"`, the smallest installation (docs/spec/statistics.md#slices).
const K: u64 = 1_200_000;

/// The part of maintain in the table of docs/spec/config.md#shares, bytes.
fn part() -> u64 {
    let spec = include_str!("../../../../docs/spec/config.md");
    let rows = spec.split("| `maintain` | ").skip(1);
    let mib: u64 = rows
        .filter_map(|row| row.split(" MiB").next()?.parse().ok())
        .next()
        .unwrap();
    mib << 20
}

/// A line of `/proc/self/status` in bytes.
fn status(name: &str) -> u64 {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find_map(|l| l.strip_prefix(name)).unwrap();
    let kib: u64 = line.trim().trim_end_matches(" kB").parse().unwrap();
    kib << 10
}

/// What this process held before the jobs: the pages of files, such as its program, and all the others.
struct Before {
    files: u64,
    own: u64,
}

impl Before {
    fn now() -> Before {
        let files = status("RssFile:");
        let own = status("VmRSS:") - files;
        Before { files, own }
    }

    /// The process never held more than `limit` beside the pages of files. The kernel takes these back, so they are not
    /// in the part of maintain; those that the jobs read count here, so the true number is lower.
    fn all_within(&self, limit: u64) {
        self.within(limit, 0);
    }

    /// The jobs never held more than `limit`: what the process held before them is no smaller for a smaller record.
    fn jobs_within(&self, limit: u64) {
        self.within(limit, self.own);
    }

    fn within(&self, limit: u64, beside: u64) {
        let files = self.files.min(status("RssFile:"));
        let peak = status("VmHWM:").saturating_sub(files + beside);
        eprintln!("held at most {} KiB of {}", peak >> 10, limit >> 10);
        assert!(peak <= limit, "{peak} of {limit} bytes");
    }
}

/// Writes, on the insert day `D`, `n` relays of lists of kind 10002 and `n` events of other kinds, from the second `from`
/// on. Half of the relays are in lists of four, each of an author of its own; the other half in versions of 200 relays of
/// one author, so no cut by the author makes them fewer. Each other event has an author of its own and two tags, as a
/// note, a reaction, a follow list, a request to delete or to vanish, a direct message or an article has them. Two
/// relays gave each event.
async fn crowd(rig: &Rig, n: u64, from: u64) {
    let url = |i: &str| format!("concat('WSS://relay', toString({i} % 5000), '.example/')");
    let lists = |events: u64, relays: u64, author: &str, seed: &str| {
        let url = url("(number * 7 + i)");
        format!(
            "SELECT 10002 AS kind, {author} AS pubkey, {from} + number % {DAY} AS created_at, \
             toFixedString(unhex(hex(sipHash128('{seed}', {from}, number))), 32) AS id, \
             arrayMap(i -> ['r', {url}, ['', 'read', 'write', 'both'][i % 4 + 1]], range({relays})) AS tags \
             FROM numbers({events})"
        )
    };
    // `author_dist` takes a statement for each first byte of a key, so these keys have 16.
    let own =
        "toFixedString(concat(char(number % 16), unhex(hex(sipHash128('author', number)))), 32)";
    let hex = |of: &str| format!("lower(hex(SHA256(toString({of}))))");
    let others = format!(
        "SELECT [1, 7, 3, 5, 62, 1059, 30023, 10000][number % 8 + 1] AS kind, {own} AS pubkey, \
         {from} + number % {DAY} AS created_at, \
         toFixedString(unhex(hex(sipHash128('other', {from}, number))), 32) AS id, \
         multiIf(kind = 62, [['relay', {}], ['relay', 'ALL_RELAYS']], \
                 [['e', {}], ['p', {}]]) AS tags FROM numbers({n})",
        url("number"),
        hex("number % 100000"),
        hex("number % 50000 + 100000"),
    );
    for select in [
        lists(n / 8, 4, own, "own"),
        lists(n / 400, 200, "toFixedString('one', 32)", "one"),
        others,
    ] {
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
             SELECT *, repeat('hello ', 50), 300, 'full', {D} FROM ({select})"
        ))
        .await;
    }
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, relay, 'req', 0, toDateTime64({T} + 60 * relay, 3, 'UTC'), {D}, kind \
         FROM events ARRAY JOIN [1, 2] AS relay WHERE created_at >= {from} AND created_at < {from} + {DAY}"
    ))
    .await;
}

// Property: the job of a day of 100,000 relays of lists, half of them of one author, and 100,000 other events holds a
// quarter of the memory of maintain at most. Source of truth: the peak that the kernel counts, against the table of
// docs/spec/config.md#shares.
#[tokio::test]
async fn a_day_stays_in_the_part() {
    let rig = Rig::new().await;
    crowd(&rig, 100_000, T).await;
    let before = Before::now();
    let report = rig.run_k(D, K).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let relays = "SELECT count() FROM write_relay_span FINAL WHERE url != ''";
    // 'both' is no marker, and stands for one that is beside none of the same list.
    assert_eq!(rig.read(relays).await, ["100000"]);
    let vanish = "SELECT count() FROM deletion FINAL WHERE tk = 'v' AND scope = ''";
    assert_eq!(rig.read(vanish).await, ["12500"]);
    before.jobs_within(part() / SMALLER);
}

/// The rebuild of `tables` from nothing, over a month with a crowd of `old` and one that goes on with one of `new`, holds
/// a quarter of the memory of maintain at most.
async fn rebuilds_in_the_part(tables: &[&str], old: u64, new: u64) -> Rig {
    let rig = whole_rig().await;
    crowd(&rig, new, T).await;
    crowd(&rig, old, T - 40 * DAY).await;
    let names = tables.join("', '");
    rig.pg(&format!("DELETE FROM derived WHERE tbl IN ('{names}')"))
        .await;
    let before = Before::now();
    let report = trigger(&rig, D).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let ended: BTreeSet<&str> = report.ended.iter().map(|ended| ended.table).collect();
    assert_eq!(ended, tables.iter().copied().collect());
    before.jobs_within(part() / SMALLER);
    rig
}

// Property: so does the rebuild of every table of the day job. Source of truth: as above.
#[tokio::test]
async fn a_rebuild_stays_in_the_part() {
    rebuilds_in_the_part(&TABLES, 25_000, 75_000).await;
}

// Property: so does that of every table of the month end, with the tables that these read. Source of truth: as above.
#[tokio::test]
async fn a_rebuild_of_the_month_end_stays_in_the_part() {
    let read = [
        "kind_day",
        "relay_day",
        "author_day",
        "author_kind",
        "author_relay",
        "author_counts",
        "list_span",
        "write_relay_span",
        "current",
        "deletion",
    ];
    let of_months = MONTHLY.into_iter().chain(OF_AUTHORS);
    let tables: Vec<&str> = of_months.chain(read).collect();
    let rig = rebuilds_in_the_part(&tables, 50_000, 1_000).await;
    let of_months = "SELECT uniqExact(month) FROM author_volume_month";
    assert_eq!(rig.read(of_months).await, ["1"]);
}

// Property: so do the two ways to take a month out of the record: a round of `keep` that announces the month and the
// round of the day after, which removes it, and the `prune` of a person. Every statistics table is built, and one has
// 100,000 rows of each month, whose copies stay. Source of truth: as above, the months that `events` holds, and the rows written
// here.
#[tokio::test]
async fn a_removal_stays_in_the_part() {
    let rig = whole_rig().await;
    rig.db.make_views().await;
    // The 3 newest months of the record never go.
    for (days, n) in [
        (220, 40_000),
        (180, 40_000),
        (60, 1_000),
        (30, 1_000),
        (0, 1_000),
    ] {
        crowd(&rig, n, T - days * DAY).await;
    }
    rig.ch(&format!(
        "INSERT INTO facet_day \
         SELECT 'note', toDate(toDateTime({T} - [220, 180][number % 2 + 1] * {DAY})), \
                concat(hex(sipHash128(number)), repeat('-', 200)), {D}, 1, 1 FROM numbers(200000)"
    ))
    .await;
    // The second round comes a day later, and waits for no day.
    rig.pg(&format!("UPDATE derived SET done_ins = {}", D + 1))
        .await;
    let before = Before::now();
    // The newest profile, contact list and relay list of an author stay, and the requests to vanish of an author of one
    // of them (docs/spec/data.md#present-state). No request of kind 5 names one here.
    let months = "SELECT DISTINCT toYYYYMM(toDateTime(created_at)) AS month FROM events \
                  WHERE kind NOT IN (0, 3, 10002) \
                    AND NOT (kind = 62 AND pubkey IN (SELECT pubkey FROM events WHERE kind IN (0, 3, 10002))) \
                  ORDER BY month";
    let kept = ["202610", "202611", "202612"];
    assert_eq!(rig.read(months).await[..2], ["202605", "202606"]);
    assert_eq!(rig.read(months).await[2..], kept);
    let keep = Keep {
        written: "3 months".to_owned(),
        limit: Limit::Months(3),
    };
    let round = async |day| {
        let round = Box::pin(keep::round(rig.job(), &keep, after(day)));
        round.await.unwrap()
    };
    round(D).await;
    let last = round(D + 1).await;
    assert!(
        matches!(&last, keep::Round::Done(done) if done.removed.is_some()),
        "{last:?}"
    );
    assert_eq!(rig.read(months).await[0], "202606");
    let action = Action::Before {
        month: Month::parse("2026-07").unwrap(),
        since: History::LiveOnly,
    };
    let pruned = prune::apply(rig.db.store(), action, Some("2026-07"), false);
    Box::pin(pruned).await.unwrap();
    assert_eq!(rig.read(months).await, kept);
    let copies = "SELECT month, count() FROM prune_stats WHERE tbl = 'facet_day' AND row != '' GROUP BY month ORDER BY month";
    assert_eq!(rig.read(copies).await, ["202605 100000", "202606 100000"]);
    before.jobs_within(part() / SMALLER);
}

// Property: a run of the ranking over 1,000,000 follows stays in the memory of maintain and the bound of the ranking,
// which its part has beside it. Source of truth: as above, and docs/spec/config.md#rank: 4 B an edge and 24 B a node.
#[tokio::test]
async fn a_ranking_stays_in_its_bound() {
    let rig = whole_rig().await;
    let key = "toFixedString(unhex(hex(sipHash128('author', {n}))), 32)";
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
         SELECT 3, {}, {T} + number % {DAY}, toFixedString(unhex(hex(sipHash128('list', number))), 32), \
                arrayMap(i -> ['p', lower(hex({}))], range(100)), '', 0, 'full', {D} FROM numbers(10000)",
        key.replace("{n}", "number"),
        key.replace("{n}", "(number * 31 + i * i) % 10000"),
    ))
    .await;
    let before = Before::now();
    assert!(rig.run_k(D, K).await.failed.is_empty());
    let seed = rig
        .read("SELECT lower(hex(min(author))) FROM list_span")
        .await;
    let (nodes, edges) = (20_000, 1_000_000);
    let view = View {
        seeds: vec![PubKey(hex::decode(&seed[0]).unwrap().try_into().unwrap())],
        publish: None,
        bound: 4 * edges + 24 * nodes,
        threads: NonZeroUsize::MIN,
        stop: Stop::RUN,
    };
    let session = Session::open(rig.job()).await.unwrap();
    let cut = D.try_into().unwrap();
    let run = Box::pin(graph::run(rig.job(), &session, &view, cut, K));
    let ran = rig.beside_collect(run).await.unwrap();
    assert!(matches!(ran, Some(Outcome::Converged(_))), "{ran:?}");
    before.all_within(part() + view.bound);
}

// Property: so does a day whose lists name so many different relays that each page of them for the URL rules is full, with
// paths that the rules make three times as long. Source of truth: as above, and the relays written here.
#[tokio::test]
async fn full_pages_of_relays_stay_in_the_part() {
    let rig = Rig::new().await;
    let url = "concat('wss://relay', leftPad(toString(number * 50 + i), 7, '0'), '.example/', repeat('\u{e9}', 330))";
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
         SELECT 10002, toFixedString('one', 32), {T} + number, \
                toFixedString(unhex(hex(sipHash128('url', number))), 32), \
                arrayMap(i -> ['r', {url}], range(50)), '', 0, 'full', {D} FROM numbers(200)"
    ))
    .await;
    let before = Before::now();
    let report = rig.run_k(D, K).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let relays = "SELECT count(), min(length(url)) FROM write_relay_span FINAL WHERE url != ''";
    assert_eq!(rig.read(relays).await, ["10000 2007"]);
    before.all_within(part());
}
