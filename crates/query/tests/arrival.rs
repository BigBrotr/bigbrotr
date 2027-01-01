//! The walk by arrival (docs/spec/api.md#arrival) on the engines of compose.yaml: which rows a client gets, in what
//! order, where each page ends, and what each request reads. The epochs are written as SQL rows, and in one test by the
//! writer of collect.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_core::doc::{EventsDoc, thousands};
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::admit;
use bigbrotr_core::{Event, EventId, Kind, Level, Method, PubKey, Received, RelayId};
use bigbrotr_query::{Budget, Cursor, Filter, Newest, Query, ReadError};
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::rebuild::trim_arrivals;
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Lane;
use common::{
    A1, ALL, ANSWER, INS, Reads, T0, acknowledge, acknowledge_of, anonymous, arrive, bodies,
    budget, database, direct, done, filter, ids_of, merge, next_of, query, rebuild, relay_month,
    rows, run, too_broad,
};
use serde_json::{Value, json};

/// The number of the first epoch of a fixture, and the distance of two epochs of collect.
const E0: u64 = 1_796_100_000_000;
const STEP: u64 = 2_000;
/// The epochs of `rising`, and those of the same table for a filter on the bodies: a request looks at about 900 of them,
/// and plans the read of each hundred.
const RISING: u64 = 500;
const TAGGED: u64 = 80;
/// Those of the walk through every row, and the budget of its requests: each half of the table is larger. A page of 500
/// bodies costs half a second of CPU, so the table is no larger than that needs.
const SLICED: u64 = 150;
const OF_SLICE: u64 = 6_000;
/// The number of the middle one of `epochs` epochs of `rising`, the first of the two with the tag.
const fn middle_of(epochs: u64) -> u64 {
    E0 + (epochs / 2 - 1) * STEP
}
const MIDDLE: u64 = middle_of(SLICED);

/// An item of a walk: the number of its epoch and its id.
type Arrived = (u64, String);

fn arrived(page: &EventsDoc) -> Vec<Arrived> {
    let items = page.items.as_ref().unwrap();
    let epoch = |ms: Option<i64>| u64::try_from(ms.unwrap()).unwrap();
    let of = |e: &bigbrotr_core::doc::EventItem| (epoch(e.arrived_ms), e.event.id.clone());
    items.iter().map(of).collect()
}

/// What a client got from its cursor to the end of the data.
struct Walk {
    items: Vec<Arrived>,
    /// The items of each page before the end.
    pages: Vec<usize>,
    /// The cursor to poll with.
    next: Cursor,
}

/// Every page of `f` from `after` to the end of the data, which is the empty page that gives the cursor sent back. Each
/// request reads at most `max` rows, and each page before the end moves `next`.
async fn walk(db: &TempDb, q: &Query, f: &Filter, after: Option<Cursor>, max: u64) -> Walk {
    let (mut items, mut pages, mut starts) = (Vec::new(), Vec::new(), Vec::new());
    let mut after = after;
    let mut behind = None;
    let all = Reads::from_now(db).await;
    let next = loop {
        starts.push(Reads::from_now(db).await);
        let page = q
            .events(f, Newest::OfAnyDate, after.as_ref(), budget(max))
            .await
            .unwrap_or_else(|e| panic!("{}, page {}: {e}", f.canonical(), pages.len()));
        let next = next_of(&page).unwrap();
        let of_page = arrived(&page);
        assert_eq!(page.page.plan, "arrival");
        assert!(of_page.len() <= usize::from(f.limit));
        if after.as_ref() == Some(&next) {
            assert!(of_page.is_empty());
            break next;
        }
        // a page that said "at the end" has nothing after it
        assert!(of_page.is_empty() || behind != Some(0));
        behind = page.behind_ms;
        assert!(behind.is_some());
        pages.push(of_page.len());
        items.extend(of_page);
        after = Some(next);
        assert!(pages.len() < 1_000, "no end: {}", f.canonical());
    };
    for (i, reads) in all.of_each(db, &starts).await.iter().enumerate() {
        assert!(rows(reads) <= max, "{}, page {i}: {reads:?}", f.canonical());
    }
    Walk { items, pages, next }
}

/// The rows of `by_arrival` whose stored body has `cond`, in the order of the walk, read by SQL from both tables.
async fn stored(db: &TempDb, cond: &str) -> Vec<Arrived> {
    db.clickhouse()
        .query(&format!(
            "SELECT DISTINCT a.epoch AS epoch, lower(hex(e.id)) AS id FROM by_arrival AS a \
             INNER JOIN (SELECT * FROM events FINAL) AS e ON hex(a.id8) = hex(substring(e.id, 1, 8)) AND a.kind = e.kind \
             AND a.created_at = e.created_at AND hex(a.pk4) = hex(substring(e.pubkey, 1, 4)) WHERE {cond} ORDER BY epoch, id"
        ))
        .fetch_all()
        .await
        .unwrap_or_else(|e| panic!("{cond}: {e}"))
}

/// The JSON of a cursor, and the cursor of a JSON. The engine does the base64url.
async fn opened(db: &TempDb, cursor: &Cursor) -> Value {
    let sql = format!("SELECT base64URLDecode('{cursor}')");
    let text: String = db.clickhouse().query(&sql).fetch_one().await.unwrap();
    serde_json::from_str(&text).unwrap()
}

/// `cursor` at another position.
async fn moved(db: &TempDb, cursor: &Cursor, epoch: u64, id: &str) -> Cursor {
    let mut wire = opened(db, cursor).await;
    wire["k"] = json!([epoch, id]);
    let sql = format!("SELECT base64URLEncode('{wire}')");
    let text: String = db.clickhouse().query(&sql).fetch_one().await.unwrap();
    Cursor::parse(text.trim_end_matches('=')).unwrap()
}

/// Events of one author in `epochs` epochs of 100, `created_at` rising by a second, one part a table: kind 7 in the first
/// and the last epoch, kind 1 in the others; the tag `t` = `x` in the middle and the last epoch.
async fn rising(epochs: u64) -> TempDb {
    let db = database().await;
    fill_rising(&db, epochs).await;
    db
}

async fn fill_rising(db: &TempDb, epochs: u64) {
    let last = epochs - 1;
    let kind = &format!("if(intDiv(number, 100) IN (0, {last}), 7, 1)");
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + number");
    let middle = epochs / 2 - 1;
    let tags = &format!("if(intDiv(number, 100) IN ({middle}, {last}), [['t', 'x']], [])");
    bodies(db, "a", epochs * 100, [kind, &author, &at, tags]).await;
    let epoch = format!("{E0} + intDiv(created_at - {T0}, 100) * {STEP}");
    arrive(db, &epoch, "1").await;
    merge(db, &["events", "by_arrival"]).await;
}

fn by_arrival(fields: &str, limit: usize) -> Filter {
    let comma = if fields.is_empty() { "" } else { ", " };
    filter(&format!(
        r#"{{{fields}{comma}"sort": "arrived_ms", "limit": {limit}}}"#
    ))
}

/// The 15,000 rows of `rising` in the order of the walk, too many pages for one test: `sliced_from_start` walks up to the
/// end of the middle epoch, `sliced_from_middle` from there. Gives the 7,500 rows of each.
async fn halves(db: &TempDb) -> (Vec<Arrived>, Vec<Arrived>) {
    let mut first: Vec<Arrived> = db
        .clickhouse()
        .query(&format!(
            "SELECT toUInt64({E0} + intDiv(created_at - {T0}, 100) * {STEP}) AS epoch, lower(hex(id)) FROM events ORDER BY epoch, id"
        ))
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(first.len(), 15_000);
    let second = first.split_off(7_500);
    assert!(first[7_499].0 == MIDDLE && second[0].0 > MIDDLE);
    (first, second)
}

// Property: a walk from no cursor over a `by_arrival` larger than the budget gives every id once, in the order (epoch,
// id), each item with the number of its epoch, and each request reads at most its budget. An open number above the middle
// epoch ends this walk there, at the cursor from which the next test goes on. Source of truth: a direct query over
// `events` with the epoch computed from `created_at`, and `system.query_log`, as admin.
#[tokio::test]
async fn sliced_from_start() {
    let db = rising(SLICED).await;
    let q = query(&db).await;
    let (expected, _) = halves(&db).await;
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch VALUES ({}, 'import:1')",
            MIDDLE + 1
        ))
        .await
        .unwrap();
    let got = walk(&db, &q, &by_arrival("", 500), None, OF_SLICE).await;
    assert_eq!(got.items, expected);
    let end = moved(&db, &got.next, MIDDLE, &"ff".repeat(32)).await;
    assert_eq!(got.next, end);
}

// Property and source of truth: those of `sliced_from_start`, from its last cursor to the end of the data. The start of
// the walk fits the budget of a visitor too, for whom the engine does not take the first epoch from the keys.
#[tokio::test]
async fn sliced_from_middle() {
    let db = rising(SLICED).await;
    let q = query(&db).await;
    let (_, expected) = halves(&db).await;
    let f = by_arrival("", 500);
    let first = q
        .events(&f, Newest::OfAnyDate, None, budget(OF_SLICE))
        .await
        .unwrap();
    let visitor = common::anonymous(&db).await;
    let of_visitor = visitor
        .events(&f, Newest::OfAnyDate, None, budget(OF_SLICE))
        .await
        .unwrap();
    assert_eq!(arrived(&of_visitor), arrived(&first));
    let middle = moved(&db, &next_of(&first).unwrap(), MIDDLE, &"ff".repeat(32)).await;
    let got = walk(&db, &q, &f, Some(middle), OF_SLICE).await;
    assert_eq!(got.items, expected);
}

// Property: a kind that only the first and the last epoch hold gives its 200 rows once, in order, with no `422`,
// although the way between them costs more than one budget: a page before the end can be empty, and moves `next` (the
// walk checks it). Source of truth: a direct query over `events` and `by_arrival`.
#[tokio::test]
async fn quiet_kind_never_stops() {
    let db = rising(RISING).await;
    let q = query(&db).await;
    let expected = stored(&db, "kind = 7").await;
    assert_eq!(expected.len(), 200);
    for limit in [30, 500] {
        let got = walk(&db, &q, &by_arrival(r#""kinds": [7]"#, limit), None, 20_000).await;
        assert_eq!(got.items, expected, "limit {limit}");
        assert!(got.pages.contains(&0), "{:?}", got.pages);
    }
}

/// A walk by a tag reads the body of every row: `body_filter_moves` walks up to the end of the middle epoch,
/// `body_filter_moves_from_middle` from there. Gives the filter and its 200 rows, 100 for each.
async fn tagged(db: &TempDb) -> (Filter, Vec<Arrived>) {
    let expected = stored(db, "tags = [['t', 'x']]").await;
    assert_eq!(expected.len(), 200);
    let middle = middle_of(TAGGED);
    assert!(expected[99].0 == middle && expected[100].0 > middle);
    (by_arrival(r##""#t": ["x"]"##, 500), expected)
}

/// Several requests of the walk found nothing and moved the cursor.
fn assert_empty(walk: &Walk) {
    let empty = walk.pages.iter().filter(|n| **n == 0).count();
    assert!(empty > 2, "{:?}", walk.pages);
}

// Property: a tag, which only the body holds, gives its rows once, in order, with no `422`, each request moving `next`
// over the rows whose body it read. An open number above the middle epoch ends this walk there, at the cursor from which
// the next test goes on. A request with no time decides nothing: `422`, and never a page that reads as the end. Source
// of truth: a direct query over `events` and `by_arrival`, and docs/spec/api.md#arrival ("A page can be short").
#[tokio::test]
async fn body_filter_moves() {
    let db = rising(TAGGED).await;
    let q = query(&db).await;
    let (f, expected) = tagged(&db).await;
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch VALUES ({}, 'import:1')",
            middle_of(TAGGED) + 1
        ))
        .await
        .unwrap();
    let got = walk(&db, &q, &f, None, 6_000).await;
    assert_eq!(got.items, expected[..100]);
    assert_empty(&got);
    let end = moved(&db, &got.next, middle_of(TAGGED), &"ff".repeat(32)).await;
    assert_eq!(got.next, end);

    let late = Budget {
        max_time: Duration::ZERO,
        ..ANSWER
    };
    let after = moved(&db, &got.next, E0, &"00".repeat(32)).await;
    for after in [None, Some(&after)] {
        let (_, fix) = too_broad(
            &q.events(&f, Newest::OfAnyDate, after, late)
                .await
                .unwrap_err(),
        );
        assert_eq!(fix, ["send the same request again", "use SQL for scans"]);
    }
}

// Property and source of truth: those of `body_filter_moves`, from its last cursor to the end of the data.
#[tokio::test]
async fn body_filter_moves_from_middle() {
    let db = rising(TAGGED).await;
    let q = query(&db).await;
    let (f, expected) = tagged(&db).await;
    let first = q
        .events(&f, Newest::OfAnyDate, None, budget(6_000))
        .await
        .unwrap();
    let middle = moved(
        &db,
        &next_of(&first).unwrap(),
        middle_of(TAGGED),
        &"ff".repeat(32),
    )
    .await;
    let got = walk(&db, &q, &f, Some(middle), 6_000).await;
    assert_eq!(got.items, expected[100..]);
    assert_empty(&got);
}

// Property: the end of the data is the empty page that gives the cursor sent; the same cursor gives the rows of the next
// epoch once it is acknowledged, with its number as `arrived_ms`, and none before. A record with no epoch gives a cursor
// from which the whole record comes later. A cursor above the end, as after a restore of an older backup or made by
// hand, comes back as it was, and the epochs above it are given. An open number holds back every epoch above it, also
// an acknowledged one, until its writer acknowledges it: a client that polls across the seals of two writers gets each
// row once, in the order of the numbers. Source of truth: the epochs written here, and docs/spec/api.md#arrival.
#[tokio::test]
async fn end_of_data() {
    let db = database().await;
    let q = query(&db).await;
    let f = by_arrival(r#""kinds": [7]"#, 500);
    let first = walk(&db, &q, &f, None, 20_000).await;
    assert!(first.items.is_empty());

    fill_rising(&db, RISING).await;
    let last = E0 + 499 * STEP;
    let got = walk(&db, &q, &f, Some(first.next), 20_000).await;
    assert_eq!(got.items, stored(&db, "kind = 7").await);
    assert_eq!(got.items[199].0, last);
    let end = q
        .events(&f, Newest::OfAnyDate, Some(&got.next), budget(1))
        .await
        .unwrap();
    assert_eq!(end.behind_ms, Some(0));
    // one item of the last epoch is left
    let one = by_arrival(r#""kinds": [7]"#, 199);
    let page = q
        .events(&one, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert!(page.behind_ms > Some(0), "{:?}", page.behind_ms);

    // Epochs of one row each: one of an import that stays open, two of collect above it.
    let add = async |salt: &'static str, epoch: u64| {
        let at = format!("{T0} - 90000000");
        bodies(&db, salt, 1, ["7", &format!("unhex('{A1}')"), &at, "[]"]).await;
        let id = format!("SHA256('{salt}0')");
        run(
            &db,
            &format!(
                "INSERT INTO by_arrival SELECT {epoch}, substring({id}, 1, 8), 7, {at}, substring(unhex('{A1}'), 1, 4)"
            ),
        )
        .await;
        db.postgres()
            .batch_execute(&format!(
                "INSERT INTO open_epoch VALUES ({epoch}, 'import:1')"
            ))
            .await
            .unwrap();
        let mut id: Vec<String> = db
            .clickhouse()
            .query(&format!("SELECT lower(hex({id}))"))
            .fetch_all()
            .await
            .unwrap();
        (epoch, id.remove(0))
    };
    let import = add("i", last + 10_000).await;
    let collect = [add("j", last + 12_000).await, add("k", last + 14_000).await];
    let wait = walk(&db, &q, &f, Some(got.next.clone()), 20_000).await;
    assert!(wait.items.is_empty());
    acknowledge(&db, &[collect[0].0, collect[1].0]).await;
    let wait = walk(&db, &q, &f, Some(wait.next), 20_000).await;
    assert!(wait.items.is_empty());
    acknowledge(&db, &[import.0]).await;
    let after = walk(&db, &q, &f, Some(wait.next), 20_000).await;
    let [one, two] = collect;
    assert_eq!(after.items, [import, one, two.clone()]);

    // A cursor above the end: the backup lost the last epoch, whose number no new epoch takes again.
    db.postgres()
        .execute(
            "DELETE FROM batch WHERE epoch = $1",
            &[&i64::try_from(two.0).unwrap()],
        )
        .await
        .unwrap();
    let hostile = moved(&db, &after.next, u64::MAX, &"ff".repeat(32)).await;
    let reads = Reads::from_now(&db).await;
    for cursor in [&after.next, &hostile] {
        let page = q
            .events(&f, Newest::OfAnyDate, Some(cursor), budget(1))
            .await
            .unwrap();
        assert_eq!(
            (ids_of(&page).len(), next_of(&page).as_ref()),
            (0, Some(cursor))
        );
    }
    assert_eq!(reads.statements(&db).await, 0);
    let new = add("l", two.0 + 1).await;
    acknowledge(&db, &[new.0]).await;
    let got = walk(&db, &q, &f, Some(after.next), 20_000).await;
    assert_eq!(got.items, [new]);
}

// Property: while the epoch of one lane is open, the walk waits below it and the other lane stores more: the empty page
// says how far behind it is, and 0 comes once nothing is stored above it, whichever lane waits. Source of truth: the
// numbers written here, and docs/spec/api.md#arrival, "How far behind".
#[tokio::test]
async fn behind_an_open_epoch_of_either_lane() {
    let f = by_arrival("", 10);
    for (waits, goes_on) in [("bulk", "live"), ("live", "bulk")] {
        let db = database().await;
        let q = query(&db).await;
        acknowledge_of(&db, waits, &[E0]).await;
        acknowledge_of(&db, goes_on, &[E0 + 1_000]).await;
        db.postgres()
            .execute(
                "INSERT INTO open_epoch VALUES ($1, $2)",
                &[&i64::try_from(E0 + 2_000).unwrap(), &waits],
            )
            .await
            .unwrap();
        acknowledge_of(&db, goes_on, &[E0 + 3_602_000]).await;
        let page = async |after: Option<Cursor>| {
            q.events(&f, Newest::OfAnyDate, after.as_ref(), ANSWER)
                .await
                .unwrap()
        };
        let start = page(None).await;
        assert_eq!(start.behind_ms, Some(3_600_001), "{waits}");
        let wait = page(next_of(&start)).await;
        assert_eq!(wait.behind_ms, Some(3_600_001), "{waits}");
        assert_eq!(next_of(&wait), next_of(&start));
        acknowledge_of(&db, waits, &[E0 + 2_000]).await;
        let end = page(next_of(&wait)).await;
        assert_eq!(end.behind_ms, Some(0), "{waits}");
    }
}

// Property: an epoch larger than the budget is read in slices of its ids: the 50 rows of a rare kind among 50,000 come
// once, in order, each request inside the budget. Source of truth: a direct query over `events` and `by_arrival`, and
// `system.query_log`, as admin.
#[tokio::test]
async fn one_large_epoch() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let kind = "if(number % 1000 = 5, 7, 1)";
    let at = format!("{T0} + number");
    bodies(&db, "o", 50_000, [kind, &author, &at, "[]"]).await;
    arrive(&db, &E0.to_string(), "1").await;
    merge(&db, &["events", "by_arrival"]).await;
    let q = query(&db).await;
    let expected = stored(&db, "kind = 7").await;
    assert_eq!(expected.len(), 50);
    let got = walk(&db, &q, &by_arrival(r#""kinds": [7]"#, 5), None, 20_000).await;
    assert_eq!(got.items, expected);
}

// Property: where the bodies of a page do not fit the rest of the budget, the page is short and the next one goes on
// after its last item with no gap; no request is refused. Source of truth: a direct query over `events` and
// `by_arrival`, and docs/spec/api.md#read-paths: a granule of 256 rows for the body of each author, about 22,000 for
// 100 of them, which do not fit 12,500.
#[tokio::test]
async fn bodies_are_halved() {
    let db = database().await;
    let at = format!("{T0} + intDiv(number * 36000, 98000)");
    let author = "SHA256(toString(number % 20000))";
    bodies(&db, "s", 98_000, ["1", author, &at, "[]"]).await;
    let epoch = format!("{E0} + intDiv(cityHash64(id) % 98000, 100) * {STEP}");
    arrive(&db, &epoch, "1").await;
    merge(&db, &["events", "by_arrival"]).await;
    let q = query(&db).await;
    let expected = stored(&db, "1").await;
    let f = by_arrival("", 100);
    let mut got = Vec::new();
    let mut after = None;
    for _ in 0..10 {
        let reads = Reads::from_now(&db).await;
        let page = q
            .events(&f, Newest::OfAnyDate, after.as_ref(), budget(12_500))
            .await
            .unwrap();
        let of_page = arrived(&page);
        assert!((1..100).contains(&of_page.len()), "{}", of_page.len());
        let reads = reads.so_far(&db).await;
        assert!(rows(&reads) <= 12_500, "{reads:?}");
        got.extend(of_page);
        after = next_of(&page);
    }
    assert_eq!(got, expected[..got.len()]);
}

// Property: a page that its bytes end has the first events by arrival that 1 MiB holds, or one larger event alone, and the
// next page goes on after them. It reads the bodies of its first 100 rows, and then those that it has room for, so no body
// of a page is read twice. The later an event arrives, the older it is, so the first ones by `created_at` are others.
// Source of truth: the sizes written here, each content with 516 bytes beside it, of which 1 MiB holds 99 events of 10 kB
// and 298 of 3 kB; and `system.query_log`, as admin.
#[tokio::test]
async fn a_page_of_large_events_reads_them_once() {
    let db = database().await;
    let q = query(&db).await;
    let mut epoch = E0;
    let mut after = None;
    for (byte, n, hundreds, want) in [
        (
            "ab",
            250,
            "if(number = 120, 12000, 100)",
            vec![(99, 1), (21, 1), (1, 1), (99, 1), (30, 1)],
        ),
        ("cd", 300, "30", vec![(298, 2), (2, 1)]),
    ] {
        let id =
            format!("unhex(concat(leftPad(hex(toUInt32(number)), 8, '0'), repeat('{byte}', 28)))");
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT 1, SHA256(toString(number % 97)), {T0} - number * 40000, {id}, unhex(repeat('00', 64)), [], \
                 repeat(repeat('x', 100), {hundreds}) AS text, length(text), 'full', {INS} FROM numbers({n})"
            ),
        )
        .await;
        let cond = format!("id IN (SELECT {id} FROM numbers({n}))");
        let number = format!("{epoch} + intDiv({T0} - created_at, 4000000) * {STEP}");
        arrive(&db, &number, &cond).await;
        let stored = stored(&db, &format!("epoch >= {epoch}")).await;
        epoch += 1_000 * STEP;
        let (mut items, mut pages) = (Vec::new(), Vec::new());
        while items.len() < stored.len() {
            let reads = Reads::from_now(&db).await;
            let (of_page, next) = page(&q, &by_arrival("", 500), after.as_ref()).await;
            pages.push((of_page.len(), reads.of(&db, "events").await.len()));
            items.extend(of_page);
            after = next;
        }
        assert_eq!(items, stored, "{hundreds}");
        assert_eq!(pages, want, "{hundreds}");
    }
}

// Property: a walk goes on after a batch whose bodies fill the page while no row of it is an item: 1 MiB holds 499 events
// of 2,100 bytes, none of the first 2,000 is on the relay, and the 100 after them are. No statement has the key ranges of
// more bodies than `TERMS`, for its text is a form field of 131,072 bytes. Source of truth: a direct query over `events`,
// `by_arrival` and `sightings`, and the statements of `system.query_log`, as admin.
#[tokio::test]
async fn a_batch_that_fills_a_page_with_no_item() {
    let db = database().await;
    run(
        &db,
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')",
    )
    .await;
    let id = "unhex(concat(leftPad(hex(toUInt32(number)), 8, '0'), repeat('ab', 28)))";
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, unhex('{A1}'), {T0} + number, {id}, unhex(repeat('00', 64)), [], repeat('x', 1584), 1584, \
             'full', {INS} FROM numbers(2100)"
        ),
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, if(created_at < {T0} + 2000, 2, 1), 'live', 0, \
             fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind FROM events"
        ),
    )
    .await;
    arrive(&db, &E0.to_string(), "1").await;
    let q = query(&db).await;
    let want = stored(
        &db,
        "e.id IN (SELECT id FROM copy_changes WHERE relay_url_id = 1)",
    )
    .await;
    assert_eq!(want.len(), 100);
    let f = by_arrival(
        &format!(r#""relay": "wss://r1.example.com", "authors": ["{A1}"]"#),
        500,
    );
    let reads = Reads::from_now(&db).await;
    let (items, _) = page(&q, &f, None).await;
    assert_eq!(items, want);
    for read in reads.of(&db, "events").await {
        let ranges = read.sql.matches("e.created_at = ").count();
        assert!((1..=502).contains(&ranges), "{ranges}");
    }
}

/// The rows of `relay_month` that relay 1 has seen, too many pages for one test: 2,000 events of the whole month, 21
/// minutes apart, in turn in one of 4 epochs. `relay_condition_moves` walks up to the end of the second epoch,
/// `relay_condition_moves_from_middle` from there. Gives the filter and the rows of each.
async fn on_a_relay() -> (TempDb, Filter, Vec<Arrived>, Vec<Arrived>) {
    let db = relay_month().await;
    run(
        &db,
        &format!(
            "INSERT INTO by_arrival SELECT {E0} + intDiv(n, 97) % 4, substring(id, 1, 8), kind, created_at, \
             substring(pubkey, 1, 4) FROM (SELECT *, row_number() OVER (ORDER BY created_at, id) - 1 AS n FROM events) \
             WHERE n % 97 = 0 AND n < 194000"
        ),
    )
    .await;
    acknowledge(&db, &[E0, E0 + 1, E0 + 2, E0 + 3]).await;
    let mut first = stored(
        &db,
        "e.id IN (SELECT id FROM copy_changes WHERE relay_url_id = 1)",
    )
    .await;
    assert!((800..1_200).contains(&first.len()), "{}", first.len());
    let second = first.split_off(first.partition_point(|(epoch, _)| *epoch < E0 + 2));
    for half in [&first, &second] {
        assert!((400..600).contains(&half.len()), "{}", half.len());
    }
    let f = by_arrival(r#""relay": "wss://r1.example.com""#, 500);
    (db, f, first, second)
}

// Property: with a `relay`, whose sightings cost more than the bodies, each matching row comes once, in order, with no
// `422`, and a request reads the bodies of exactly the rows that its position moved over: none for a row that it did
// not decide. The third epoch, still open, ends this walk before it, at the cursor from which the next test goes on.
// Source of truth: a direct query over `events`, `by_arrival` and `sightings`, and the statements of `system.query_log`,
// as admin.
#[tokio::test]
async fn relay_condition_moves() {
    let (db, f, expected, _) = on_a_relay().await;
    let q = query(&db).await;
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch VALUES ({}, 'import:1')",
            E0 + 2
        ))
        .await
        .unwrap();
    let got = walk(&db, &q, &f, None, 1_000_000).await;
    assert_eq!(got.items, expected);
    let end = moved(&db, &got.next, E0 + 1, &"ff".repeat(32)).await;
    assert_eq!(got.next, end);

    let mut after = moved(&db, &got.next, E0, &"00".repeat(32)).await;
    for _ in 0..3 {
        let reads = Reads::from_now(&db).await;
        let page = q
            .events(&f, Newest::OfAnyDate, Some(&after), budget(1_000_000))
            .await
            .unwrap();
        let next = next_of(&page).unwrap();
        let of_events = reads.of(&db, "events").await;
        let bodies: usize = of_events
            .iter()
            .map(|r| r.sql.matches("e.created_at = ").count())
            .sum();
        let mut at = Vec::new();
        for cursor in [&after, &next] {
            let k = opened(&db, cursor).await["k"].clone();
            at.push(format!(
                "({}, unhex('{}'))",
                k[0],
                k[1].as_str().unwrap().split_at(16).0
            ));
        }
        let decided: u64 = db
            .clickhouse()
            .query(&format!(
                "SELECT uniqExact(epoch, id8) FROM by_arrival WHERE (epoch, id8) > {} AND (epoch, id8) <= {}",
                at[0], at[1]
            ))
            .fetch_one()
            .await
            .unwrap();
        assert!(decided > 0);
        assert_eq!(u64::try_from(bodies).unwrap(), decided);
        after = next;
    }
}

// Property and source of truth: those of `relay_condition_moves`, from its last cursor to the end of the data.
#[tokio::test]
async fn relay_condition_moves_from_middle() {
    let (db, f, _, expected) = on_a_relay().await;
    let q = query(&db).await;
    let first = q
        .events(&f, Newest::OfAnyDate, None, budget(1_000_000))
        .await
        .unwrap();
    let middle = moved(&db, &next_of(&first).unwrap(), E0 + 1, &"ff".repeat(32)).await;
    let got = walk(&db, &q, &f, Some(middle), 1_000_000).await;
    assert_eq!(got.items, expected);
}

// Property: a row of `by_arrival` gives the items of its body and nothing else: two ids with one 8-byte prefix in one
// epoch are two items, also when a page ends between them; an id that two epochs hold is an item in each; a row whose
// body is not stored, of an epoch that a crash cut or of an event that a prune removed, is no item and stops no walk.
// Each other field of the filter applies, on both columns that the locator holds and those that it does not. Source
// of truth: the rows written here, and a direct query over `events` for each filter.
#[tokio::test]
async fn an_item_for_each_body() {
    let db = database().await;
    let twin = |n: u8| format!("{}{n:048x}", "ab".repeat(8));
    let author = format!("unhex('{A1}')");
    // the first two differ in the end of the id alone, so they share one row of `by_arrival`
    for (n, at) in [(1, T0), (2, T0), (3, T0 + 1)] {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 VALUES (1, {author}, {at}, unhex('{}'), unhex(repeat('00', 64)), [], 'x', 1, 'full', {INS})",
                twin(n)
            ),
        )
        .await;
    }
    let other = "SHA256(toString(number % 3))";
    let tags = "[['t', if(number % 2 = 0, 'x', 'y')]]";
    let at = format!("{T0} + number");
    bodies(
        &db,
        "e",
        40,
        ["if(number < 20, 1, 30023)", other, &at, tags],
    )
    .await;
    arrive(&db, &E0.to_string(), "1").await;
    arrive(
        &db,
        &(E0 + 1).to_string(),
        &format!("id = unhex('{}')", twin(3)),
    )
    .await;
    // a version competes for its coordinate when it was seen at most a day before its `created_at`
    run(
        &db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind \
             FROM events"
        ),
    )
    .await;
    // two rows with no body
    run(
        &db,
        &format!("INSERT INTO by_arrival SELECT {E0} + number, unhex(repeat('00', 8)), 1, {T0}, 'none' FROM numbers(2)"),
    )
    .await;
    let q = query(&db).await;
    let all = stored(&db, "1").await;
    assert_eq!(all.len(), 44);
    for limit in [1, 2, 7, 500] {
        let got = walk(&db, &q, &by_arrival("", limit), None, 1_000_000).await;
        assert_eq!(got.items, all, "limit {limit}");
        assert!(limit == 500 || got.pages.contains(&limit));
    }

    let hash = |n: u8| format!("lower(hex(SHA256('{n}')))");
    let sql = format!("SELECT {}", hash(1));
    let author: String = db.clickhouse().query(&sql).fetch_one().await.unwrap();
    let ids: Vec<String> = direct(&db, "kind = 30023").await;
    for (fields, cond) in [
        (r#""kinds": [30023]"#.to_owned(), "kind = 30023".to_owned()),
        (
            format!(r#""authors": ["{author}", "{A1}"]"#),
            format!("pubkey IN (unhex('{author}'), unhex('{A1}'))"),
        ),
        (
            r##""#t": ["y"], "kinds": [1]"##.to_owned(),
            "kind = 1 AND tags = [['t', 'y']]".to_owned(),
        ),
        (
            format!(r#""since": {}, "until": {}"#, T0 + 5, T0 + 9),
            format!("created_at BETWEEN {} AND {}", T0 + 5, T0 + 9),
        ),
        (
            format!(r#""ids": ["{}", "{}"]"#, twin(3), ids[3]),
            format!("e.id IN (unhex('{}'), unhex('{}'))", twin(3), ids[3]),
        ),
    ] {
        let expected = stored(&db, &cond).await;
        assert!(!expected.is_empty(), "{fields}");
        for limit in [3, 500] {
            let got = walk(&db, &q, &by_arrival(&fields, limit), None, 1_000_000).await;
            assert_eq!(got.items, expected, "{fields}, limit {limit}");
        }
    }
    // the current version of a coordinate alone, and none of one that is not stored
    let address = |d: &str| format!(r#""coordinates": ["30023:{author}:{d}"]"#);
    let current = direct(&db, &format!("kind = 30023 AND pubkey = unhex('{author}')")).await;
    let got = walk(&db, &q, &by_arrival(&address(""), 500), None, 1_000_000).await;
    assert_eq!(got.items, [(E0, current[0].clone())]);
    let got = walk(&db, &q, &by_arrival(&address("none"), 500), None, 1_000_000).await;
    assert!(got.items.is_empty());
}

// Property: a request whose addresses do not fit names what makes it pass, and that passes: a client that halves its list
// at each refusal gets the current version of every address once, each request inside the budget. The same request
// again, or fewer coordinates with the same cursor, does not pass. The longest list that the first request takes is taken
// at every cursor up to the end. A page by `created_at`, a count, and too many ids name what passes in the same way.
// Only a request that its time ended is worth sending again, and one address or id has no fewer. Source of truth: a
// direct query over `events` for the newest version of each author, and docs/spec/api.md#errors (`query-too-broad`).
#[tokio::test]
async fn too_many_addresses() {
    let db = database().await;
    // three versions of 5,000 authors, on the insert day of their rows: none is from the future
    let author = "SHA256(toString(number % 5000))";
    let at = format!("{INS} * 86400 + number");
    bodies(&db, "v", 15_000, ["30023", author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    let epoch = format!("{E0} + intDiv(created_at - {INS} * 86400, 1000) * {STEP}");
    arrive(&db, &epoch, "1").await;
    merge(&db, &["events", "by_arrival", "id_index"]).await;
    let q = query(&db).await;
    let max = 6_000;
    let newest: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(pubkey)) AS pk, argMax(lower(hex(id)), created_at) FROM events \
             WHERE pubkey IN (SELECT SHA256(toString(number)) FROM numbers(40)) GROUP BY pubkey ORDER BY pk",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(newest.len(), 40);
    let coordinates = |of: &[(String, String)]| {
        let of: Vec<String> = of
            .iter()
            .map(|(pk, _)| format!("\"30023:{pk}:\""))
            .collect();
        format!(r#""coordinates": [{}]"#, of.join(", "))
    };
    let ids = |of: &[(String, String)]| {
        let of: Vec<String> = of.iter().map(|(_, id)| format!("\"{id}\"")).collect();
        format!(r#""ids": [{}]"#, of.join(", "))
    };
    let versions = |of: &[(String, String)]| {
        let of: Vec<String> = of.iter().map(|(_, id)| format!("unhex('{id}')")).collect();
        format!("e.id IN ({})", of.join(", "))
    };
    let (sql, fewer) = ("use SQL for scans", "fewer coordinates");

    let all = by_arrival(&coordinates(&newest), 500);
    let whole = q
        .events(&all, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    let start = moved(&db, &next_of(&whole).unwrap(), E0, &"00".repeat(32)).await;
    for _ in 0..2 {
        let (_, fix) = too_broad(
            &q.events(&all, Newest::OfAnyDate, None, budget(max))
                .await
                .unwrap_err(),
        );
        assert_eq!(fix, [fewer, sql]);
        let refused = q
            .events(&all, Newest::OfAnyDate, Some(&start), budget(max))
            .await
            .unwrap_err();
        let without = "fewer coordinates, without the cursor";
        assert_eq!(too_broad(&refused).1, [without, sql]);
    }
    // a list between the half that addresses may take and the whole budget: the answer says why
    let pks: Vec<String> = newest[..20]
        .iter()
        .map(|(pk, _)| format!("unhex('{pk}')"))
        .collect();
    let (.., rows, _): (String, String, u64, u64, u64) = db
        .clickhouse()
        .query(&format!(
            "EXPLAIN ESTIMATE SELECT id FROM events WHERE kind = 30023 AND pubkey IN ({})",
            pks.join(", ")
        ))
        .fetch_one()
        .await
        .unwrap();
    assert!(max / 2 < rows && rows < max, "{rows}");
    let f = by_arrival(&coordinates(&newest[..20]), 500);
    let refused = q
        .events(&f, Newest::OfAnyDate, None, budget(max))
        .await
        .unwrap_err();
    assert_eq!(too_broad(&refused).0, None);
    assert_eq!(
        refused.problem().detail,
        format!(
            "to tell which version of each address is current takes more rows than this request has left for it (all the \
             reads of a request share its budget); the budget is {} rows or {} s",
            thousands(max),
            ANSWER.max_time.as_secs()
        )
    );
    let some = by_arrival(&coordinates(&newest[..5]), 500);
    let other = q
        .events(&some, Newest::OfAnyDate, Some(&start), budget(max))
        .await
        .unwrap_err();
    assert_eq!(other.problem().status, 400);

    // as the fix says, without the cursor
    let (mut left, mut got) = (vec![&newest[..]], Vec::new());
    while let Some(part) = left.pop() {
        let f = by_arrival(&coordinates(part), 500);
        match q.events(&f, Newest::OfAnyDate, None, budget(max)).await {
            Ok(_) => got.extend(walk(&db, &q, &f, None, max).await.items),
            Err(e) => {
                assert_eq!(too_broad(&e).1, [fewer, sql]);
                let (a, b) = part.split_at(part.len() / 2);
                left.extend([a, b]);
            }
        }
    }
    got.sort();
    assert_eq!(got, stored(&db, &versions(&newest)).await);

    let mut longest = 0;
    while q
        .events(
            &by_arrival(&coordinates(&newest[..=longest]), 500),
            Newest::OfAnyDate,
            None,
            budget(max),
        )
        .await
        .is_ok()
    {
        longest += 1;
    }
    assert!((2..40).contains(&longest), "{longest}");
    let part = &newest[..longest];
    let to_the_end = walk(&db, &q, &by_arrival(&coordinates(part), 500), None, max).await;
    assert_eq!(to_the_end.items, stored(&db, &versions(part)).await);

    let late = Budget {
        max_time: Duration::ZERO,
        ..ANSWER
    };
    let (_, fix) = too_broad(
        &q.events(&all, Newest::OfAnyDate, None, late)
            .await
            .unwrap_err(),
    );
    assert_eq!(fix, ["send the same request again", fewer, sql]);

    // the other paths that look up each value of a list
    type Fields<'f> = &'f dyn Fn(&[(String, String)]) -> String;
    let paths: [(Fields<'_>, &str); 2] = [(&coordinates, fewer), (&ids, "fewer ids")];
    for (fields, fewer) in paths {
        let f = |of: &[(String, String)]| filter(&format!("{{{}}}", fields(of)));
        let page = q
            .events(&f(&newest), Newest::OfAnyDate, None, budget(max))
            .await
            .unwrap_err();
        assert_eq!(too_broad(&page).1, [fewer, sql]);
        let count = q.count(&f(&newest), None, budget(max)).await.unwrap_err();
        assert_eq!(too_broad(&count).1, [fewer, sql]);
        let mut got = Vec::new();
        for part in newest.chunks(5) {
            got.extend(ids_of(
                &q.events(&f(part), Newest::OfAnyDate, None, budget(max))
                    .await
                    .unwrap(),
            ));
            assert_eq!(
                q.count(&f(part), None, budget(max)).await.unwrap().count,
                Some(5)
            );
        }
        got.sort();
        let mut expected: Vec<String> = newest.iter().map(|(_, id)| id.clone()).collect();
        expected.sort();
        assert_eq!(got, expected);
        let one = q
            .events(&f(&newest[..1]), Newest::OfAnyDate, None, budget(100))
            .await
            .unwrap_err();
        assert_eq!(too_broad(&one).1, [sql]);
    }
}

/// An event of the first test key; its signature is 64 zero bytes, which no part of this test checks.
fn event(created_at: u64, content: &str) -> Event {
    let mut e = Event {
        id: EventId([0; 32]),
        pubkey: PubKey([0x11; 32]),
        created_at,
        kind: Kind(1),
        tags: Vec::new(),
        content: content.to_owned(),
        sig: [0; 64],
    };
    e.id = e.computed_id();
    e
}

// Property: a client that keeps its last cursor gets, on its next poll, an event that history wrote after it, although
// its `created_at` is two years older than every event that the client has; a poll by `created_at` from the newest event
// that it has misses it. The epochs are those of the writer of collect. Source of truth: the events committed here.
#[tokio::test]
async fn history_rows_after_cursor() {
    let db = database().await;
    let relay = canonical("wss://history.example.com").unwrap();
    let relay = db.store().relay_id(&relay, "operator").await.unwrap();
    let mut writer = db.writer().await;
    let mut commit = async |sealed: i64, events: &[Event]| {
        let number = open_epoch::take(db.postgres(), BodyWriter::Collect(Lane::Live), sealed)
            .await
            .unwrap();
        let mut epoch = testkit::epoch(number);
        for e in events {
            epoch.push(admitted(e, relay), Seen::New);
        }
        testkit::seal(&mut epoch, sealed, sealed);
        writer.commit(&epoch).await.unwrap();
        number
    };
    let sealed = i64::try_from(T0).unwrap() * 1_000;
    let live = [event(T0 - 20, "live 1"), event(T0 - 10, "live 2")];
    let one = commit(sealed, &live).await;
    let q = query(&db).await;
    let f = by_arrival("", 100);
    let got = walk(&db, &q, &f, None, 1_000_000).await;
    let mut expected: Vec<Arrived> = live.iter().map(|e| (one, hex::encode(e.id.0))).collect();
    expected.sort();
    assert_eq!(got.items, expected);

    let old = event(T0 - 2 * 365 * 86_400, "found by history");
    let two = commit(sealed + 2_000, std::slice::from_ref(&old)).await;
    let got = walk(&db, &q, &f, Some(got.next), 1_000_000).await;
    assert_eq!(got.items, [(two, hex::encode(old.id.0))]);
    let by_time = filter(&format!(r#"{{"since": {}}}"#, T0 - 10));
    let missed = q
        .events(&by_time, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(ids_of(&missed), [hex::encode(live[1].id.0)]);
}

/// The copy of `e` that `relay` sent, admitted as a known id: its signature is not checked.
fn admitted(e: &Event, relay: RelayId) -> bigbrotr_core::verify::Admitted {
    // the first 8 bytes of SHA-256 over 64 zero bytes
    const OF_ZEROS: [u8; 8] = [0xf5, 0xa5, 0xfd, 0x42, 0xd1, 0x6a, 0x20, 0x30];
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let received = Received {
        relay,
        method: Method::Req,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms: i64::try_from(T0).unwrap() * 1_000,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&received, &KindPolicy::all(Level::Full), 1 << 20, |_| {
        Some(OF_ZEROS)
    })
    .unwrap()
}

// Property (race): a client without a token that follows an id gets its event once, also when the event is stored while
// a page is read. Stored while the walk waits for its end, it is on that page; stored after the end was read, while the
// walk waits for its look at `id_index`, it is on the next one: no position passes an event that the page left out.
// Source of truth: the epochs written here, and docs/spec/api.md#arrival ("Many ids or coordinates"). A lock of
// PostgreSQL holds each of the two reads: of the table of the open numbers, and one that a view in place of `derived`
// asks for at the row of `id_index`.
#[tokio::test]
async fn an_id_stored_while_a_page_is_read() {
    let db = database().await;
    epoch_of(&db, "live", E0, 3).await;
    db.postgres()
        .batch_execute(
            "INSERT INTO derived (tbl, done_insert_day, epoch, state, updated) VALUES ('id_index', 0, 1, 'ok', now()); \
             ALTER TABLE derived RENAME TO derived_row; \
             CREATE VIEW derived AS SELECT * FROM derived_row \
             WHERE CASE WHEN tbl = 'id_index' THEN pg_advisory_xact_lock_shared(1) IS NOT NULL ELSE true END",
        )
        .await
        .unwrap();
    let q = anonymous(&db).await;
    let holds = [
        (
            "BEGIN; LOCK TABLE open_epoch IN ACCESS EXCLUSIVE MODE",
            "COMMIT",
            1,
        ),
        (
            "SELECT pg_advisory_lock(1)",
            "SELECT pg_advisory_unlock(1)",
            2,
        ),
    ];
    for (hold, release, of_page) in holds {
        let number = E0 + of_page * STEP;
        let salt = format!("held {of_page} ");
        let id = format!("SELECT lower(hex(SHA256('{salt}0')))");
        let id: String = db.clickhouse().query(&id).fetch_one().await.unwrap();
        let f = by_arrival(&format!(r#""ids": ["{id}"]"#), 10);
        let store = async {
            // each test has a database of its own
            let waits = "SELECT count(*) FROM pg_locks AS l INNER JOIN pg_stat_activity AS a USING (pid) \
                         WHERE NOT l.granted AND a.datname = current_database()";
            while db
                .postgres()
                .query_one(waits, &[])
                .await
                .unwrap()
                .get::<_, i64>(0)
                == 0
            {}
            let author = format!("unhex('{A1}')");
            bodies(&db, &salt, 1, ["1", &author, &T0.to_string(), "[]"]).await;
            let cond = format!("id = unhex('{id}')");
            run(
                &db,
                &format!(
                    "INSERT INTO id_index (id8, created_at, kind, pk4) \
                     SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events WHERE {cond}"
                ),
            )
            .await;
            arrive(&db, &number.to_string(), &cond).await;
            db.postgres().batch_execute(release).await.unwrap();
        };
        db.postgres().batch_execute(hold).await.unwrap();
        let ((first, next), ()) = tokio::join!(page(&q, &f, None), store);
        let (second, next) = page(&q, &f, next.as_ref()).await;
        let (third, _) = page(&q, &f, next.as_ref()).await;
        let stored = vec![(number, id)];
        let want = if of_page == 1 {
            (stored, Vec::new())
        } else {
            (Vec::new(), stored)
        };
        assert_eq!((first, second), want, "{hold}");
        assert_eq!(third, [], "{hold}");
    }
}

/// `n` events that arrive in the epoch `number`, acknowledged by `writer`.
async fn epoch_of(db: &TempDb, writer: &str, number: u64, n: u64) {
    let salt = format!("e{number}-");
    let at = format!("{T0} + number");
    bodies(db, &salt, n, ["1", &format!("unhex('{A1}')"), &at, "[]"]).await;
    let cond =
        format!("id IN (SELECT SHA256(concat('{salt}', toString(number))) FROM numbers({n}))");
    arrive(db, &number.to_string(), &cond).await;
    db.postgres()
        .execute(
            "UPDATE batch SET writer = $1 WHERE epoch = $2",
            &[&writer, &i64::try_from(number).unwrap()],
        )
        .await
        .unwrap();
}

/// The page of `f` after `after`, with no limit of the budget in the way.
async fn page(q: &Query, f: &Filter, after: Option<&Cursor>) -> (Vec<Arrived>, Option<Cursor>) {
    let page = q.events(f, Newest::OfAnyDate, after, ANSWER).await.unwrap();
    (arrived(&page), next_of(&page))
}

/// The items of `f` in pages of its limit, and the cursor to poll with; none when `arrived_until` ended the walk.
async fn to_its_end(q: &Query, f: &Filter) -> (Vec<Arrived>, Option<Cursor>) {
    let (mut items, mut after) = (Vec::new(), None);
    loop {
        let (of_page, next) = page(q, f, after.as_ref()).await;
        items.extend(of_page);
        if next.is_none() || next == after {
            return (items, next);
        }
        after = next;
        assert!(items.len() < 1_000);
    }
}

/// The millisecond `ms` of the minute of `E0`, as a time value: `E0` is 2026-12-01T04:40:00Z.
fn instant(ms: u64) -> String {
    let ms = ms - E0;
    assert!(ms < 60_000);
    format!("2026-12-01T04:40:{:02}.{:03}Z", ms / 1_000, ms % 1_000)
}

// Property: `arrived_since=T` gives every row of the epoch at T and of the later ones once, and none of the earlier;
// `arrived_until=T` ends with the epoch at T. It has no `next` once the end of the walk is at or after T, and polls as
// every walk while an epoch at or before T can still come: before a later one is acknowledged, and while a number is
// open. The same whoever wrote the epochs: T at an epoch of collect, inside a run of import blocks, after the last
// epoch of collect, and on a record of an import alone. A cursor made by hand moves no walk before its start. Source of
// truth: docs/spec/api.md#arrival ("Where the walk starts"), and the epochs written here, read by SQL.
#[tokio::test]
async fn arrival_starts_at_an_instant() {
    let collect = [E0, E0 + STEP, E0 + 2 * STEP];
    let import = [10, 20, 30].map(|ms| E0 + 2 * STEP + ms);
    for (of_collect, of_import) in [(&collect[..], &import[..]), (&[], &import)] {
        let db = database().await;
        for number in of_collect {
            epoch_of(&db, "live", *number, 3).await;
        }
        for number in of_import {
            epoch_of(&db, "import:7", *number, 3).await;
        }
        let q = query(&db).await;
        let epochs = [of_collect, of_import].concat();
        let last = import[2];
        for t in [
            E0,
            E0 + STEP,
            import[0] - 5,
            import[1],
            import[1] + 1,
            last,
            last + 1,
        ] {
            for limit in [2, 500] {
                let since = by_arrival(&format!(r#""arrived_since": "{}""#, instant(t)), limit);
                let (items, next) = to_its_end(&q, &since).await;
                assert_eq!(
                    items,
                    stored(&db, &format!("epoch >= {t}")).await,
                    "from {t}"
                );
                assert_eq!(items.len(), 3 * epochs.iter().filter(|e| **e >= t).count());
                assert!(next.is_some(), "from {t}");

                let until = by_arrival(&format!(r#""arrived_until": "{}""#, instant(t)), limit);
                let (items, next) = to_its_end(&q, &until).await;
                assert_eq!(items, stored(&db, &format!("epoch <= {t}")).await, "to {t}");
                assert_eq!(items.len(), 3 * epochs.iter().filter(|e| **e <= t).count());
                assert_eq!(next.is_none(), t <= last, "to {t}");
            }
        }
        // a second as the end holds its last millisecond, so the blocks of the import
        let second = (E0 + 2 * STEP) / 1_000;
        let both = format!(r#""arrived_since": {second}, "arrived_until": {second}"#);
        let (items, next) = to_its_end(&q, &by_arrival(&both, 2)).await;
        assert_eq!(
            items,
            stored(&db, &format!("epoch >= {}", second * 1_000)).await
        );
        assert!(next.is_some());

        // by hand, before the start
        let since = by_arrival(&format!(r#""arrived_since": "{}""#, instant(last)), 500);
        let (_, next) = page(&q, &since, None).await;
        let hand = moved(&db, &next.unwrap(), 0, &"00".repeat(32)).await;
        let (items, _) = page(&q, &since, Some(&hand)).await;
        assert_eq!(items, stored(&db, &format!("epoch = {last}")).await);

        // the epoch at the end comes late: its number is open below one that is acknowledged
        let t = last + 10;
        let until = by_arrival(&format!(r#""arrived_until": "{}""#, instant(t)), 500);
        let (_, before) = to_its_end(&q, &until).await;
        db.postgres()
            .batch_execute(&format!("INSERT INTO open_epoch VALUES ({t}, 'import:7')"))
            .await
            .unwrap();
        epoch_of(&db, "live", t + 1, 1).await;
        let (items, wait) = page(&q, &until, before.as_ref()).await;
        assert!(items.is_empty() && wait.is_some());
        epoch_of(&db, "import:7", t, 2).await;
        let (items, next) = page(&q, &until, wait.as_ref()).await;
        assert_eq!(items, stored(&db, &format!("epoch = {t}")).await);
        assert_eq!((items.len(), next), (2, None));
    }
}

// Property: after the old weeks are removed a walk with no bound has each row that is left, a cursor from there on goes
// on, and a cursor or an instant before it is refused with the way through `export`. Source of truth:
// docs/spec/api.md#arrival ("Where the walk starts"), and the rows read by SQL.
#[tokio::test]
async fn a_position_before_the_window_is_refused() {
    const WEEK: u64 = 604_800_000;
    let db = database().await;
    let q = query(&db).await;
    let start = E0 / WEEK * WEEK;
    for number in [start - 5, start, start + WEEK] {
        epoch_of(&db, "live", number, 3).await;
    }
    let all = by_arrival("", 2);
    let (_, old) = page(&q, &all, None).await;
    let from = by_arrival(&format!(r#""arrived_since": {}"#, start / 1_000), 2);
    let (_, kept) = page(&q, &from, None).await;

    let today = std::time::UNIX_EPOCH + Duration::from_millis(start + WEEK);
    let removed = trim_arrivals(db.store(), 7, today).await.unwrap();
    assert_eq!(removed, 1);
    let (items, _) = to_its_end(&q, &all).await;
    assert_eq!((items.len(), &items), (6, &stored(&db, "1").await));
    let (items, _) = to_its_end(&q, &from).await;
    assert_eq!(items.len(), 6);
    let (items, _) = page(&q, &from, kept.as_ref()).await;
    assert_eq!(items, stored(&db, "1").await[2..4]);

    let since = by_arrival(&format!(r#""arrived_since": {}"#, start / 1_000 - 1), 2);
    for (f, after) in [(&all, old.as_ref()), (&since, None)] {
        let refused = q
            .events(f, Newest::OfAnyDate, after, budget(1_000_000))
            .await
            .unwrap_err();
        assert!(
            matches!(refused, ReadError::ArrivalNotKept { from } if from == start),
            "{refused}"
        );
        let doc = serde_json::to_value(refused.problem()).unwrap();
        assert_eq!(doc["type"], "/docs/problems#arrival-not-kept");
        assert!(
            doc["fix"][0].as_str().unwrap().contains("bigbrotr export"),
            "{doc}"
        );
    }
}

// Property: the tail of the relay gives each event of the epochs of a lane once and in their order, in pages of any
// size, and none of the other lane or of an import; an epoch that one of these holds open below them delays nothing,
// though the walk of `events` waits for it; with a `since` it gives the events created then or later alone, and reaches
// the same end; a tail whose position is older than the arrivals that are kept goes on at the first one. Source of
// truth: docs/spec/api.md#archive-relay ("The live tail"), and the epochs written here.
#[tokio::test]
async fn the_tail_waits_for_no_other_writer() {
    const WEEK: u64 = 604_800_000;
    let db = database().await;
    let q = query(&db).await;
    let start = E0 / WEEK * WEEK;
    let empty = q.arrivals_end(Lane::Live).await.unwrap();
    epoch_of(&db, "live", start - 5, 3).await;
    let old = q.arrivals_end(Lane::Live).await.unwrap();
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch VALUES ({start}, 'import:7'), ({start} + 1, 'bulk')"
        ))
        .await
        .unwrap();
    epoch_of(&db, "import:8", start + 2, 2).await;
    epoch_of(&db, "live", start + 3, 3).await;
    epoch_of(&db, "bulk", start + 4, 2).await;
    epoch_of(&db, "live", start + 5, 3).await;
    let tail_of = async |lane, since, mut at, bytes| {
        let mut ids = Vec::new();
        loop {
            let budget = budget(1_000_000);
            let read = q.arrived(lane, || since, at, bytes, budget).await.unwrap();
            ids.extend(read.events.iter().map(|e| hex::encode(e.id().0)));
            if read.at == at {
                assert_eq!(at, q.arrivals_end(lane).await.unwrap());
                return ids;
            }
            at = read.at;
        }
    };
    let tail = async |at, bytes| tail_of(Lane::Live, None, at, bytes).await;
    let ids = async |of: String| -> Vec<String> {
        let rows = stored(&db, &of).await;
        rows.into_iter().map(|(_, id)| id).collect()
    };
    let new = ids(format!("epoch IN ({}, {})", start + 3, start + 5)).await;
    assert_eq!(new.len(), 6);
    for bytes in [1, 1 << 20] {
        assert_eq!(tail(old, bytes).await, new);
    }
    let all = [ids(format!("epoch = {}", start - 5)).await, new.clone()].concat();
    assert_eq!(tail(empty, 1).await, all);
    // the lane with an open epoch below; its events were created at `T0` and one second later
    let of_bulk = ids(format!("epoch = {}", start + 4)).await;
    let later = ids(format!("epoch = {} AND e.created_at > {T0}", start + 4)).await;
    assert_eq!((of_bulk.len(), later.len()), (2, 1));
    for (since, want) in [
        (None, of_bulk.clone()),
        (Some(T0), of_bulk),
        (Some(T0 + 1), later),
        (Some(T0 + 2), vec![]),
    ] {
        assert_eq!(
            tail_of(Lane::Bulk, since, empty, 1).await,
            want,
            "{since:?}"
        );
    }
    // the walk of `events` ends below the open epoch
    let (items, _) = to_its_end(&q, &by_arrival("", 500)).await;
    assert_eq!(items.len(), 3);

    let today = std::time::UNIX_EPOCH + Duration::from_millis(start + WEEK);
    assert_eq!(trim_arrivals(db.store(), 7, today).await.unwrap(), 1);
    for at in [empty, old] {
        assert_eq!(tail(at, 1).await, new);
    }
}

// Property: the tail says up to when it has given every event of its lane: the number of an epoch at its end, 1 before it in
// its middle; with nothing after it the time, or 1 before the number that the lane holds open, and never past that; the number
// of another writer does not hold it. Source of truth: docs/spec/flow.md#epoch-number (a number is taken before the first row
// is sent), and the epochs written here.
#[tokio::test]
async fn an_idle_tail_moves_with_the_time() {
    let db = database().await;
    let q = query(&db).await;
    let tail = async |at, bytes| {
        let budget = budget(1_000_000);
        let read = q.arrived(Lane::Live, || None, at, bytes, budget).await;
        let read = read.unwrap();
        (read.events.len(), read.at, read.whole_ms)
    };
    let open = async |sql: String| db.postgres().batch_execute(&sql).await.unwrap();
    let from_now = Wall.now_ms().cast_unsigned();
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    let (n, at, whole_ms) = tail(start, 1 << 20).await;
    assert_eq!((n, at), (0, start));
    assert!(whole_ms >= from_now, "{whole_ms}");

    epoch_of(&db, "live", E0, 2).await;
    let (n, middle, whole_ms) = tail(start, 1).await;
    assert_eq!((n, whole_ms), (1, E0 - 1));
    let (n, end, whole_ms) = tail(middle, 1 << 20).await;
    assert_eq!((n, whole_ms), (1, E0));
    open(format!(
        "INSERT INTO open_epoch VALUES ({E0} + 1, 'import:7'), ({E0} + 2, 'bulk')"
    ))
    .await;
    assert!(tail(end, 1).await.2 >= from_now);
    open(format!("INSERT INTO open_epoch VALUES ({E0} + 3, 'live')")).await;
    assert_eq!(tail(end, 1).await, (0, end, E0 + 2));
}

/// The second `created_at` of row `number` of a page over many months: the first second of each of 58 months from 2020-01
/// on and the second before it, the first second of 2039-12 and its last one, the first one of 2040, then both ends of
/// `created_at`.
const OVER_MONTHS: &str = "arrayElement(arrayConcat( \
    arrayMap(k -> toUInt64(toUnixTimestamp(toDateTime('2020-01-01 00:00:00', 'UTC') + toIntervalMonth(intDiv(k, 2))) - k % 2), \
      range(116)), \
    [toUInt64(2206310400), 2208988799, 2208988800, 0, 18446744073709551615]), number + 1)";
const OF_MONTHS: u64 = 121;

// Property: a page whose events lie in many months has each of them once and in its order, wherever a month ends, in pages
// of any size: the walk by arrival, the tail of the relay and a page by `created_at`. It takes the statements of a page of
// one month. Source of truth: a direct query over both tables, and `system.query_log`, as admin.
#[tokio::test]
async fn a_page_over_many_months() {
    let db = database().await;
    let q = query(&db).await;
    let author = format!("unhex('{A1}')");
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    for (salt, at, epoch) in [
        ("far", OVER_MONTHS.to_owned(), E0),
        ("near", format!("{T0} + number"), E0 + STEP),
    ] {
        let kind = "1 + number % 2";
        bodies(&db, salt, OF_MONTHS, [kind, &author, &at, "[]"]).await;
        let of = format!(
            "id IN (SELECT SHA256(concat('{salt}', toString(number))) FROM numbers({OF_MONTHS}))"
        );
        arrive(&db, &epoch.to_string(), &of).await;
    }
    let want = stored(&db, "1").await;
    assert_eq!(want.len(), usize::try_from(2 * OF_MONTHS).unwrap());
    for limit in [7, 121, 500] {
        let (items, _) = to_its_end(&q, &by_arrival("", limit)).await;
        assert_eq!(items, want, "{limit} a page");
    }

    // a page of the many months, and one of the one month
    let mut after = None;
    let mut sent = Vec::new();
    for _ in 0..2 {
        let reads = Reads::from_now(&db).await;
        let (items, next) = page(&q, &by_arrival("", 121), after.as_ref()).await;
        assert_eq!(items.len(), 121);
        sent.push(reads.of(&db, "events").await.len());
        after = next;
    }
    assert_eq!(sent, [2, 2]);

    let of_tail = q.arrived(Lane::Live, || None, start, 1 << 20, ANSWER).await;
    let ids: Vec<String> = of_tail
        .unwrap()
        .events
        .iter()
        .map(|e| hex::encode(e.id().0))
        .collect();
    let want: Vec<String> = want.into_iter().map(|(_, id)| id).collect();
    assert_eq!(ids, want);

    let ids: Vec<String> = want.iter().map(|id| format!("\"{id}\"")).collect();
    let f = filter(&format!(r#"{{"ids": [{}], "limit": 500}}"#, ids.join(", ")));
    rebuild(&db, &ALL).await;
    let by_time = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    assert_eq!(ids_of(&by_time), direct(&db, "1").await);
}

// Property: a page of the tail takes the same statements whatever its events are, so that it follows what arrives: the
// rows, the bodies, and for those that have versions the last closed day, beside the current versions of the page in one
// read of the store, which is not counted here. It has up to 500 events of any number of
// epochs, or as many as its bytes hold, and no event comes twice. Source of truth: `system.query_log`, as admin, and the
// epochs written here.
#[tokio::test]
async fn a_page_of_the_tail_has_few_statements() {
    const PAGE: u64 = 1 << 20;
    let db = database().await;
    let q = query(&db).await;
    let mut at = q.arrivals_end(Lane::Live).await.unwrap();
    let mut number = E0;
    // 99 events of 10 kB, each with 512 bytes beside its content, are the most in 1 MiB
    for (kind, epochs, n, bytes, pages, statements) in [
        (1, 1, 1, 1, 1, 2),
        (1, 20, 5, 1, 1, 2),
        (1, 1, 1_200, 1, 3, 2),
        (30_023, 1, 1_200, 1, 3, 3),
        (1, 1, 600, 10_000, 7, 2),
    ] {
        let what = format!("{epochs} epochs with {n} of kind {kind}, {bytes} bytes each");
        let first = number;
        for _ in 0..epochs {
            run(
                &db,
                &format!(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                     SELECT {kind}, SHA256(toString(number % 97)), {T0} + number % 60, SHA256(concat('{number}-', toString(number))), \
                     unhex(repeat('00', 64)), [['d', toString(number)]], repeat('x', {bytes}), {bytes}, 'full', {INS} \
                     FROM numbers({n})"
                ),
            )
            .await;
            let cond = format!(
                "id IN (SELECT SHA256(concat('{number}-', toString(number))) FROM numbers({n}))"
            );
            arrive(&db, &number.to_string(), &cond).await;
            number += STEP;
        }
        let reads = Reads::from_now(&db).await;
        let (mut ids, mut taken) = (Vec::new(), 0);
        loop {
            let page = q.arrived(Lane::Live, || None, at, PAGE, ANSWER).await;
            let page = page.unwrap();
            if page.at == at {
                break;
            }
            assert!(page.events.len() <= 500, "{what}");
            ids.extend(page.events.iter().map(|e| hex::encode(e.id().0)));
            at = page.at;
            taken += 1;
        }
        let of = stored(&db, &format!("epoch >= {first}")).await;
        let of: Vec<String> = of.into_iter().map(|(_, id)| id).collect();
        assert_eq!(ids, of, "{what}");
        assert_eq!(taken, pages, "{what}");
        assert_eq!(reads.statements(&db).await, pages * statements, "{what}");
    }
}

// Property: a limit of the engine does not stop the tail. While the bodies of a page are too large together for the memory
// of one statement, or read too many rows, the page gets smaller and each event comes once. Source of truth: the events
// written here: 200 of 100 kB, of which a statement with 50 MB cannot read half; then 40 authors in 20 granules, with a
// budget of 12.
#[tokio::test]
async fn a_limit_of_the_engine_does_not_stop_the_tail() {
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    let write = async |ids: &str, author: &str, content: &str, n: u64| {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT 1, {author}, {} + number, SHA256(concat('{ids}', toString(number))), unhex(repeat('00', 64)), [], \
                 {content} AS c, length(c), 'full', {INS} FROM numbers({n})",
                E0 / 1_000
            ),
        )
        .await;
    };
    let tail = async |mut at, max: u64| {
        let (mut ids, mut sizes) = (Vec::new(), Vec::new());
        loop {
            let page = q.arrived(Lane::Live, || None, at, 1 << 20, budget(max));
            let page = page.await.unwrap();
            if page.at == at {
                return (at, ids, sizes);
            }
            sizes.push(u64::try_from(page.events.len()).unwrap());
            ids.extend(page.events.iter().map(|e| hex::encode(e.id().0)));
            at = page.at;
        }
    };
    let one = format!("unhex('{A1}')");
    write("large", &one, "repeat('x', 100000)", 200).await;
    arrive(&db, &E0.to_string(), "1").await;
    let reader = db.reader().await;
    let limit = async |bytes: u64| {
        let sql = format!("ALTER USER {reader} MODIFY SETTINGS max_memory_usage = {bytes}");
        run(&db, &sql).await;
    };
    limit(50_000_000).await;
    let (at, ids, large) = tail(start, 1_000_000).await;
    let of = stored(&db, "1").await;
    assert_eq!(ids, of.into_iter().map(|(_, id)| id).collect::<Vec<_>>());
    assert_eq!(ids.len(), 200);

    limit(1_000_000_000).await;
    write("many", "SHA256(toString(number))", "'x'", 20 * 256).await;
    let few = "id IN (SELECT SHA256(concat('many', toString(number * 125))) FROM numbers(40))";
    arrive(&db, &(E0 + STEP).to_string(), few).await;
    let (_, ids, sizes) = tail(at, 12 * 256).await;
    let of = stored(&db, &format!("a.epoch = {}", E0 + STEP)).await;
    assert_eq!(ids, of.into_iter().map(|(_, id)| id).collect::<Vec<_>>());
    assert_eq!(ids.len(), 40);
    // the page after a halved one asks for as many rows as that one had, not for twice as many
    let asked: Vec<u64> = db
        .query_log(
            "SELECT toUInt64(extract(query, 'LIMIT ([0-9]+) WITH TIES')) FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND log_comment = 'query arrival read' \
             AND query LIKE '%by_arrival%' ORDER BY event_time_microseconds",
            large.len() + sizes.len(),
        )
        .await;
    assert_eq!(asked[large.len()..][..2], [500, sizes[0]]);
}

// Property: a page of large events asks for the bodies that have room, not for 500 at each step: after a page that its
// bytes ended the next one has at most twice its rows, and 500 again once no row waits. Source of truth: the 40 events of
// 500 kB written here, two for each page of 1 MiB, and `system.query_log`, as admin, for the rows that each page asks for.
#[tokio::test]
async fn a_page_of_large_events_asks_for_few() {
    let db = database().await;
    let q = query(&db).await;
    let mut at = q.arrivals_end(Lane::Live).await.unwrap();
    let write = async |number: u64, n: u64| {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT 1, unhex('{A1}'), {T0} + number, SHA256(concat('{number}-', toString(number))), \
                 unhex(repeat('00', 64)), [], repeat('x', 500000), 500000, 'full', {INS} FROM numbers({n})"
            ),
        )
        .await;
        let of = format!(
            "id IN (SELECT SHA256(concat('{number}-', toString(number))) FROM numbers({n}))"
        );
        arrive(&db, &number.to_string(), &of).await;
    };
    let mut pages = Vec::new();
    for (number, n) in [(E0, 40), (E0 + STEP, 1)] {
        write(number, n).await;
        loop {
            let page = q.arrived(Lane::Live, || None, at, 1 << 20, ANSWER).await;
            let page = page.unwrap();
            if page.at == at {
                break;
            }
            pages.push(page.events.len());
            at = page.at;
        }
    }
    assert_eq!(pages, [vec![2; 20], vec![1]].concat());
    let asked: Vec<u64> = db
        .query_log(
            "SELECT toUInt64(extract(query, 'LIMIT ([0-9]+) WITH TIES')) FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND log_comment = 'query arrival read' \
             AND query LIKE '%by_arrival%' ORDER BY event_time_microseconds",
            pages.len(),
        )
        .await;
    assert_eq!(asked, [vec![500], vec![4; 19], vec![500]].concat());
}

// Property: the tail gives the body that a merge would keep, though no part is merged: an event once whose `lean` row came
// first, and none that the operator has lowered, though its `full` row is still there. Source of truth:
// docs/spec/data.md#events (the version rule, `lowered`), and the rows written here, each in a part of its own.
#[tokio::test]
async fn the_tail_takes_the_row_that_wins() {
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    run(&db, "SYSTEM STOP MERGES events").await;
    let mut ids = Vec::new();
    for (n, rows) in [
        [("full", 0), ("lean", 1)].as_slice(),
        &[("lean", 0), ("full", 0)],
        &[("full", 0), ("full", 0)],
        &[("lean", 0)],
    ]
    .iter()
    .enumerate()
    {
        let id = format!("{n:02x}").repeat(32);
        for (level, lowered) in *rows {
            let content = if *level == "full" { "x" } else { "" };
            run(
                &db,
                &format!(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day, lowered) \
                     VALUES (1, unhex('{A1}'), {T0}, unhex('{id}'), unhex(repeat('00', 64)), [], '{content}', 1, '{level}', {INS}, {lowered})"
                ),
            )
            .await;
        }
        ids.push(id);
    }
    arrive(&db, &E0.to_string(), "1").await;
    let page = q.arrived(Lane::Live, || None, start, 1 << 20, ANSWER).await;
    let page = page.unwrap();
    let got: Vec<String> = page.events.iter().map(|e| hex::encode(e.id().0)).collect();
    assert_eq!(got, ids[1..3]);
    assert_eq!(page.at, q.arrivals_end(Lane::Live).await.unwrap());
}

// Property: on any mix of rows whose parts are not merged the tail gives the ids that `FINAL` gives, in the order of
// arrival and each once: a poorer and a richer row of one id, two of one level with another insert day, a lowered row
// before and after a `full` one, a deleted row, versions that another one has replaced; new events beside
// some of the last hours and years, in pages that end by their rows or by their bytes. Source of truth: `events FINAL` and
// `current` by SQL, over rows that a hash of their number makes.
#[tokio::test]
async fn the_tail_gives_what_a_merge_keeps() {
    const IDS: u64 = 1_500;
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    // No merge, but the mutation of a delete.
    let no_merge = "ALTER TABLE events MODIFY SETTING max_bytes_to_merge_at_max_space_in_pool = 1";
    run(&db, no_merge).await;
    let h = |of: &str| format!("cityHash64(number, '{of}')");
    for part in 0..6 {
        let level = h(&format!("level {part}"));
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day, lowered) \
             SELECT [1, 7, 0, 30023][{kind} % 4 + 1], SHA256(toString({author} % 40)), \
                    if({time} % 3 = 0, {now} - {time} % 630720000, {now} + 60 - {time} % 7200), SHA256(toString(number)), \
                    unhex(repeat('00', 64)), [['d', toString({author} % 3)]], \
                    if(l = 'full', repeat('x', {size} % 3000), ''), {size} % 3000, l, {INS} - {insert_day} % 3, \
                    {level} % 11 = 0 AS is_lowered \
             FROM (SELECT number, ['meta', 'lean', 'full', 'full', 'full'][{level} % 5 + 1] AS l FROM numbers({IDS})) \
             WHERE {there} % 3 = 0",
            now = E0 / 1_000,
            kind = h("kind"),
            author = h("author"),
            time = h("time"),
            size = h("size"),
            insert_day = h(&format!("insert_day {part}")),
            there = h(&format!("there {part}")),
        );
        run(&db, &sql).await;
    }
    run(
        &db,
        "DELETE FROM events WHERE cityHash64(id, 'gone') % 20 = 0 AND level = 'full'",
    )
    .await;
    let coordinate = "kind, pubkey, if(kind = 0, '', tags[1][2])";
    run(
        &db,
        &format!(
            "INSERT INTO current SELECT {coordinate} AS d, max((created_at, bitNot(id))), 1 FROM events FINAL \
             WHERE kind IN (0, 30023) GROUP BY kind, pubkey, d"
        ),
    )
    .await;
    done(&db, "current", INS, "ok").await;
    let epoch = format!("{E0} + cityHash64(id, 'epoch') % 5 * {STEP}");
    arrive(&db, &epoch, "1").await;

    let of = stored(
        &db,
        &format!(
            "e.level = 'full' AND (e.kind NOT IN (0, 30023) OR (e.created_at, bitNot(e.id)) IN \
             (SELECT max((created_at, bitNot(id))) FROM events FINAL WHERE kind IN (0, 30023) GROUP BY {coordinate}))"
        ),
    )
    .await;
    let of: Vec<String> = of.into_iter().map(|(_, id)| id).collect();
    assert!((400..1_000).contains(&of.len()), "{}", of.len());
    // the last one has no room for a read by the times
    for (bytes, budget) in [
        (1 << 20, ANSWER),
        (50_000, ANSWER),
        (1 << 20, budget(3_000)),
    ] {
        let (mut ids, mut at) = (Vec::new(), start);
        loop {
            let page = q.arrived(Lane::Live, || None, at, bytes, budget).await;
            let page = page.unwrap();
            if page.at == at {
                break;
            }
            ids.extend(page.events.iter().map(|e| hex::encode(e.id().0)));
            at = page.at;
        }
        assert_eq!(ids, of, "pages of {bytes} bytes, {budget:?}");
    }
}

/// `n` events of 40 authors, whose ids are the hashes of `ids` and a number, created at the SQL `time`.
async fn write_of_40(db: &TempDb, ids: &str, time: &str, n: u64) {
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SELECT 1, SHA256(toString(number % 40)), {time}, SHA256(concat('{ids} ', toString(number))), \
         unhex(repeat('00', 64)), [], 'x', 1, 'full', {INS} FROM numbers({n})"
    );
    run(db, &sql).await;
}

/// Four parts of one month, in which each of 40 authors fills a granule of 256 rows with times from `age` seconds before
/// `E0` back to 10,000 before that, and 40 events of the minute after `E0`. The epoch `E0` has these and the event `one` of
/// the first part.
async fn new_events_beside_large_parts(db: &TempDb, age: u64, one: u64) {
    let now = E0 / 1_000;
    run(db, "SYSTEM STOP MERGES events").await;
    for part in 0..4 {
        // one event of each part is dated in the future, as in an archive
        let time = format!("if(number = 7, {now} + 3600, {now} - {age} - number % 10000)");
        write_of_40(db, &format!("old {part}"), &time, 40 * 256).await;
    }
    write_of_40(db, "new", &format!("{now} + 60 + number"), 40).await;
    let of_page = format!(
        "id IN (SELECT SHA256(concat('new ', toString(number))) FROM numbers(40)) OR id = SHA256('old 0 {one}')"
    );
    arrive(db, &E0.to_string(), &of_page).await;
}

// Property: a page of new events and one old one reads few granules, not one for each author in each older part for the
// new ones, and not each one that has the time of the old one. Source of truth: docs/spec/data.md#events ("The index of the
// times"), and the rows of `new_events_beside_large_parts`: by the authors alone, and by the times alone, the page reads
// 40,000 of them.
#[tokio::test]
async fn new_events_open_no_older_part() {
    let db = database().await;
    let q = query(&db).await;
    let at = q.arrivals_end(Lane::Live).await.unwrap();
    new_events_beside_large_parts(&db, 3_600, 5_000).await;
    let reads = Reads::from_now(&db).await;
    let page = q.arrived(Lane::Live, || None, at, 1 << 20, ANSWER).await;
    let page = page.unwrap();
    assert_eq!(page.events.len(), 41);
    let read = rows(&reads.so_far(&db).await);
    assert!(read < 20 * 256, "{read} rows");
    assert_eq!(page.at, q.arrivals_end(Lane::Live).await.unwrap());
    // the walk of a client reads them in the same way
    let reads = Reads::from_now(&db).await;
    let (items, _) = to_its_end(&q, &by_arrival("", 500)).await;
    assert_eq!(items, stored(&db, "1").await);
    let read = rows(&reads.of(&db, "events").await);
    assert!(read < 20 * 256, "{read} rows by the walk");
}

// Property: a walk reads an event of the last hour by its key where its time is in many granules: an event 11 minutes old
// is in a large part that was merged just now. Source of truth: docs/spec/api.md#arrival ("For whom the walk is"), and the
// rows of `new_events_beside_large_parts`: by its time the page reads 40,000 of them, by its key a granule of each part.
#[tokio::test]
async fn a_walk_reads_by_the_key_where_the_time_is_in_many_granules() {
    let db = database().await;
    let q = query(&db).await;
    new_events_beside_large_parts(&db, 600, 60).await;
    run(&db, "DELETE FROM by_arrival WHERE created_at > 1796100000 SETTINGS lightweight_deletes_sync = 2").await;
    let reads = Reads::from_now(&db).await;
    let (items, _) = to_its_end(&q, &by_arrival("", 500)).await;
    assert_eq!(items, stored(&db, "1").await);
    assert_eq!(items.len(), 1);
    let read = rows(&reads.of(&db, "events").await);
    assert!((1..10 * 256).contains(&read), "{read} rows");
}

// Property: a page of new and old events is inside its budget also where the new ones cost more by their times than by
// their keys, and it moves the cursor: 40 new events whose times are in each granule of 20,480 rows, and 40 old ones in
// granules of their own. By the keys a part of the page fits; by the times of the new ones and the keys of the old ones it
// is over each budget here. Source of truth: a direct query over `events` and `by_arrival`, and `system.query_log`, as
// admin.
#[tokio::test]
async fn new_and_old_events_fit_the_budget_together() {
    let db = database().await;
    let now = E0 / 1_000;
    run(&db, "SYSTEM STOP MERGES events").await;
    // 40 authors with 512 events each, of the last hour and of the same hour a year before
    let mut of_page = Vec::new();
    for (ids, start) in [("new", now - 3_000), ("old", now - 31_536_000)] {
        let time = format!("{start} + number % 2999");
        write_of_40(&db, ids, &time, 40 * 512).await;
        of_page.push(format!(
            "id IN (SELECT SHA256(concat('{ids} ', toString(number * 41))) FROM numbers(40))"
        ));
    }
    arrive(&db, &E0.to_string(), &of_page.join(" OR ")).await;
    let q = query(&db).await;
    let expected = stored(&db, "1").await;
    assert_eq!(expected.len(), 80);
    for max in [23_000, 25_000] {
        let got = walk(&db, &q, &by_arrival("", 80), None, max).await;
        assert_eq!(got.items, expected, "{max}");
    }
}

// Property: a client that follows with `since` keeps pace while history fills the store: its walk reads the bodies of the
// events that it gives and of no other one, by their times, in one statement, while 50,000 older events arrive in the same
// epochs. Source of truth: the 40 new events written here, a direct query over `events` and `by_arrival`, and
// `system.query_log`, as admin.
#[tokio::test]
async fn since_keeps_a_follower_off_the_history() {
    let db = database().await;
    let now = E0 / 1_000;
    let author = "SHA256(toString(number % 5000))";
    let old = format!("{now} - 200000 - number * 1500");
    bodies(&db, "history", 50_000, ["1", author, &old, "[]"]).await;
    let new = format!("{now} + number * 2");
    bodies(&db, "live", 40, ["1", author, &new, "[]"]).await;
    // 40 epochs of 1,250 events of history and one new one
    let epoch = format!(
        "{E0} + {STEP} * if(created_at >= {now}, intDiv(created_at - {now}, 2) + 1, intDiv({now} - 200000 - created_at, 1500) % 40 + 1)"
    );
    arrive(&db, &epoch, "1").await;
    let q = query(&db).await;
    let expected = stored(&db, &format!("e.created_at >= {now}")).await;
    assert_eq!(expected.len(), 40);
    let since = format!(r#""since": {}"#, now - 48 * 3_600);
    let reads = Reads::from_now(&db).await;
    let (items, _) = to_its_end(&q, &by_arrival(&since, 500)).await;
    assert_eq!(items, expected);
    let bodies = reads.of(&db, "events").await;
    assert_eq!(
        bodies.iter().map(|read| read.gives).collect::<Vec<_>>(),
        [40]
    );
    assert!(rows(&bodies) < 5 * 256, "{} rows", rows(&bodies));
}

// Property: when an event of the last hour is in a large part, the page is refused once and then read whole, that event by
// its author. Source of truth: docs/spec/api.md#archive-relay ("The live tail"), and the rows of
// `new_events_beside_large_parts` with one 11 minutes old: with it among the new ones, and by the authors alone, the page
// reads 40,000, over the 15,000 of this budget.
#[tokio::test]
async fn a_refused_page_asks_only_the_newest_by_their_times() {
    let db = database().await;
    let q = query(&db).await;
    let at = q.arrivals_end(Lane::Live).await.unwrap();
    new_events_beside_large_parts(&db, 600, 60).await;
    let reads = Reads::from_now(&db).await;
    let page = q.arrived(Lane::Live, || None, at, 1 << 20, budget(15_000));
    let page = page.await.unwrap();
    assert_eq!(page.events.len(), 41);
    // the rows of the epoch, the refused read of the bodies and the second one
    assert_eq!(reads.statements(&db).await, 3);
    assert_eq!(page.at, q.arrivals_end(Lane::Live).await.unwrap());
}

// Property: a page of the tail asks from when on it takes events once it knows its epochs: one that is acknowledged in
// between is in the next page, with the events that a subscription wants which began in between. In the other order its
// events are passed over. Source of truth: docs/spec/api.md#archive-relay ("The live tail"), and the epochs written
// here, the second one while the page asks.
#[tokio::test(flavor = "multi_thread")]
async fn the_tail_asks_from_when_on_after_its_epochs() {
    let db = database().await;
    let q = query(&db).await;
    let start = q.arrivals_end(Lane::Bulk).await.unwrap();
    epoch_of(&db, "bulk", E0, 2).await;
    let since = || {
        let write = epoch_of(&db, "bulk", E0 + STEP, 2);
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(write));
        Some(T0 + 60)
    };
    let page = q.arrived(Lane::Bulk, since, start, 1 << 20, ANSWER).await;
    let page = page.unwrap();
    assert!(page.events.is_empty());
    let page = q
        .arrived(Lane::Bulk, || Some(T0), page.at, 1 << 20, ANSWER)
        .await
        .unwrap();
    let ids: Vec<String> = page.events.iter().map(|e| hex::encode(e.id().0)).collect();
    let of = stored(&db, &format!("epoch = {}", E0 + STEP)).await;
    assert_eq!(ids, of.into_iter().map(|(_, id)| id).collect::<Vec<_>>());
    assert_eq!(ids.len(), 2);
}

// Property: `arrived_since=now` gives no item and the cursor of the end of the data, which gives the next epoch and
// nothing before it, also one whose number was open at that moment and also from a record with no epoch; with an
// `arrived_until` that has passed there is nothing to wait for. Source of truth: docs/spec/api.md#arrival, and the
// epochs written here.
#[tokio::test]
async fn arrival_starts_now() {
    let db = database().await;
    let q = query(&db).await;
    let now = by_arrival(r#""arrived_since": "now""#, 500);
    let (items, empty) = page(&q, &now, None).await;
    assert!(items.is_empty() && empty.is_some());

    epoch_of(&db, "live", E0, 3).await;
    let (items, next) = page(&q, &now, None).await;
    assert!(items.is_empty());
    assert_eq!(page(&q, &now, next.as_ref()).await, (vec![], next.clone()));
    epoch_of(&db, "import:7", E0 + 1, 2).await;
    let (items, _) = page(&q, &now, next.as_ref()).await;
    assert_eq!(items, stored(&db, &format!("epoch = {}", E0 + 1)).await);
    assert_eq!(items.len(), 2);
    let (items, _) = page(&q, &now, empty.as_ref()).await;
    assert_eq!(items, stored(&db, "1").await);

    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO open_epoch VALUES ({}, 'import:7')",
            E0 + 5
        ))
        .await
        .unwrap();
    epoch_of(&db, "live", E0 + 6, 1).await;
    let (_, next) = page(&q, &now, None).await;
    epoch_of(&db, "import:7", E0 + 5, 1).await;
    let (items, _) = page(&q, &now, next.as_ref()).await;
    let epochs: Vec<u64> = items.iter().map(|(epoch, _)| *epoch).collect();
    assert_eq!(epochs, [E0 + 5, E0 + 6]);

    let passed = format!(
        r#""arrived_since": "now", "arrived_until": "{}""#,
        instant(E0 + 2)
    );
    assert_eq!(
        page(&q, &by_arrival(&passed, 500), None).await,
        (vec![], None)
    );
}
