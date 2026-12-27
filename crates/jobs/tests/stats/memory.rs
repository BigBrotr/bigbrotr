//! The memory of maintain (docs/spec/config.md#shares): its jobs leave their data in the engines, so one part of the
//! memory is enough at every size of the record. Each test runs jobs on a record whose rows, brought home, pass that
//! part, and reads the most that its process ever held: nextest runs a test in a process of its own, so these are the
//! jobs and a small rig.

use std::num::NonZeroUsize;

use bigbrotr_core::PubKey;
use bigbrotr_core::rank::Stop;
use bigbrotr_jobs::graph::{self, Outcome, View};
use bigbrotr_jobs::io::keep::{self, Keep, Limit};
use bigbrotr_jobs::stats::rebuild;
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::ops::prune::{self, Action, History, Month};

use crate::rebuild::{rig as whole_rig, trigger};
use crate::rig::{D, DAY, Rig, T, after};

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

/// The pages of files, such as its program, that this process holds now. The kernel takes them back, so they are not in
/// the part of maintain.
fn files() -> u64 {
    status("RssFile:")
}

/// This process never held more than `limit` beside the pages of its files. These are the fewer of `before`, those of
/// before the jobs, and of now: the kernel can take pages back while the jobs run, and then the peak has fewer than
/// before. What the process read of its program since then counts too, so the true number is lower.
fn holds_within(limit: u64, before: u64) {
    let peak = status("VmHWM:") - before.min(files());
    eprintln!("the process held at most {} KiB", peak >> 10);
    assert!(peak <= limit, "{peak} of {limit} bytes");
}

/// Writes, on the insert day `D`, `n` relays of lists of kind 10002 and `n` events of other kinds, from the second `from`
/// on. Half of the relays are in lists of four, each of an author of its own; the other half in versions of 200 relays of
/// one author, so no cut by the author makes them fewer. Each other event has an author of its own and two tags, as a
/// note, a reaction, a follow list, a request to delete or to vanish, a direct message or an article has them. Two
/// relays gave each event.
pub(crate) async fn crowd(rig: &Rig, n: u64, from: u64) {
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
    let own = "toFixedString(unhex(hex(sipHash128('author', number))), 32)";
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
             SELECT *, 'hello', 5, 'full', {D} FROM ({select})"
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

// Property: the job of a day of 400,000 relays of lists, half of them of one author, and 400,000 other events stays in
// the memory of maintain, and so does the job of the day after it, which reads the lists again as they were before.
// Source of truth: the peak that the kernel counts, against the table of docs/spec/config.md#shares.
#[tokio::test]
async fn a_day_stays_in_the_part() {
    let rig = Rig::new().await;
    crowd(&rig, 400_000, T).await;
    let files = files();
    let report = rig.run_k(D, K).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let relays = "SELECT count() FROM write_relay_span FINAL WHERE url != ''";
    // 'both' is no marker, and stands for one that is beside none of the same list.
    assert_eq!(rig.read(relays).await, ["400000"]);
    let vanish = "SELECT count() FROM deletion FINAL WHERE tk = 'v' AND scope = ''";
    assert_eq!(rig.read(vanish).await, ["50000"]);
    holds_within(part(), files);
}

// Property: so does the rebuild of every table from nothing, over two months, with each table of the month end among
// them. Source of truth: as above.
#[tokio::test]
async fn a_rebuild_stays_in_the_part() {
    let rig = whole_rig().await;
    crowd(&rig, 300_000, T).await;
    crowd(&rig, 100_000, T - 40 * DAY).await;
    rig.pg("DELETE FROM derived").await;
    let files = files();
    let report = trigger(&rig, D).await.unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let of_months = "SELECT uniqExact(month) FROM author_volume_month";
    assert_eq!(rig.read(of_months).await, ["1"]);
    holds_within(part(), files);
}

// Property: so do the two ways of maintain and of a person to take a month out of the record: `prune`, and a round of
// `keep` that announces the next month and the round of the day after, which removes it. Source of truth: as above, and
// the months that `events` holds.
#[tokio::test]
async fn a_removal_stays_in_the_part() {
    let rig = whole_rig().await;
    // The 3 newest months of the record never go.
    for (days, n) in [
        (220, 130_000),
        (180, 130_000),
        (60, 1_000),
        (30, 1_000),
        (0, 130_000),
    ] {
        crowd(&rig, n, T - days * DAY).await;
    }
    rig.pg("DELETE FROM derived").await;
    let files = files();
    let build = async || {
        let run = Box::pin(rebuild::trigger(rig.job(), after(D), K));
        let report = rig.beside_collect(run).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    };
    build().await;
    let months = "SELECT DISTINCT partition_id FROM system.parts WHERE database = currentDatabase() \
                  AND table = 'events' AND active ORDER BY partition_id";
    let kept = ["202610", "202611", "202612"];
    assert_eq!(rig.read(months).await[..2], ["202605", "202606"]);
    assert_eq!(rig.read(months).await[2..], kept);
    let action = Action::Before {
        month: Month::parse("2026-06").unwrap(),
        since: History::LiveOnly,
    };
    let pruned = prune::apply(rig.db.store(), action, Some("2026-06"), false);
    Box::pin(pruned).await.unwrap();
    // A round removes nothing while a table waits for its rebuild.
    build().await;
    let keep = Keep {
        written: "3 months".to_owned(),
        limit: Limit::Months(3),
    };
    // With no collect: a removal waits until a running one has stopped its writes.
    let round = async |day| {
        let round = Box::pin(keep::round(rig.job(), &keep, after(day)));
        round.await.unwrap().unwrap()
    };
    round(D).await;
    let last = round(D + 1).await;
    assert!(last.removed.is_some(), "{last:?}");
    assert_eq!(rig.read(months).await, kept);
    holds_within(part(), files);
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
    let files = files();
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
    holds_within(part() + view.bound, files);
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
    let files = files();
    let report = rig.run_k(D, K).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let relays = "SELECT count(), min(length(url)) FROM write_relay_span FINAL WHERE url != ''";
    assert_eq!(rig.read(relays).await, ["10000 2007"]);
    holds_within(part(), files);
}
