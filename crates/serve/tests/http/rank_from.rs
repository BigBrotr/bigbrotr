//! `GET /v1/rank` over a socket (docs/spec/api.md#res-rank): the list of the run, and the estimates from one key with
//! their places at once and the graph in memory.

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;

use bigbrotr_core::PubKey;
use bigbrotr_core::nip19::{Input, encode};
use bigbrotr_core::rank::{Edge, OutGraph, Source, WALKS, walks};
use bigbrotr_core::time::age;
use bigbrotr_serve::http::App;
use bigbrotr_serve::{http, web};
use bigbrotr_store::Store;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::common::{
    HOUR, OPS, READ, access, asked, get, installation, query_over, start, visitor,
};

/// Room for the graphs of these tests.
const WIDE: u64 = 1 << 26;

fn key(n: u16) -> [u8; 32] {
    let mut key = [0x5a; 32];
    key[..2].copy_from_slice(&(n.wrapping_mul(40_503)).to_be_bytes());
    key[30..].copy_from_slice(&n.to_be_bytes());
    key
}

fn hex(n: u16) -> String {
    hex::encode(key(n))
}

/// `n` keys: the key 0 follows every other, which follow each their next one, and the last one nobody.
pub(crate) fn wheel(run: u32, n: u16) -> Ranking {
    let score = |i: u16| 1.0 / (f64::from(i) + 2.0) / f64::from(n);
    let keys = (0..n).map(|i| Ranked {
        pubkey: key(i),
        score: score(i),
        rank: 0,
    });
    let spokes = (1..n).map(|i| (key(0), key(i)));
    let rim = (1..n - 1).map(|i| (key(i), key(i + 1)));
    Ranking::of(run, keys.collect(), spokes.chain(rim).collect())
}

/// A public serve with seeds, whose operator core reads through `operator`, with `bound` bytes for the walks.
async fn serve(db: &TempDb, operator: Store, bound: u64) -> SocketAddr {
    let operator = Box::pin(query_over(db, operator)).await.ranking(true);
    let anonymous = db.store_as(&visitor(db).await).await;
    let anonymous = Box::pin(query_over(db, anonymous)).await.ranking(true);
    let installation = Box::pin(installation(&db.postgres_url())).await;
    let app = App::public(access(), operator, anonymous, installation);
    start(
        Arc::new(app.limited(HOUR).walking(bound)),
        http::api(),
        web::base(),
    )
    .await
}

pub(crate) async fn direct(db: &TempDb, bound: u64) -> SocketAddr {
    let reader = db.store_as(&db.reader().await).await;
    serve(db, reader, bound).await
}

/// A way to the ClickHouse of `db` that holds each read of a graph back while it is shut.
struct Gate {
    addr: SocketAddr,
    open: watch::Sender<bool>,
    /// The reads of a graph that came.
    came: watch::Receiver<usize>,
}

impl Gate {
    async fn new(db: &TempDb) -> Gate {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (open, is_open) = watch::channel(true);
        let (tell, came) = watch::channel(0);
        let target = db.clickhouse_addr().to_owned();
        tokio::spawn(async move {
            while let Ok((from, _)) = listener.accept().await {
                let to = TcpStream::connect(&target).await.unwrap();
                let (mut from, mut back) = from.into_split();
                let (mut answers, mut to) = to.into_split();
                let (mut is_open, tell) = (is_open.clone(), tell.clone());
                tokio::spawn(async move { tokio::io::copy(&mut answers, &mut back).await });
                tokio::spawn(async move {
                    let mut part = vec![0; 1 << 16];
                    while let Ok(n @ 1..) = from.read(&mut part).await {
                        if part[..n].windows(10).any(|w| w == b"rank_edges") {
                            tell.send_modify(|came| *came += 1);
                            is_open.wait_for(|open| *open).await.unwrap();
                        }
                        to.write_all(&part[..n]).await.unwrap();
                    }
                });
            }
        });
        Gate { addr, open, came }
    }

    async fn serve(&self, db: &TempDb, bound: u64) -> SocketAddr {
        let reader = db.reader().await;
        serve(db, db.store_through(&reader, self.addr).await, bound).await
    }
}

/// `n` and more tries, until the answer is what the test waits for.
async fn until(addr: SocketAddr, target: &str, holds: impl Fn(u16, &Value) -> bool) -> Value {
    for _ in 0..10_000 {
        let answer = get(addr, target).await;
        let body = answer.json();
        if holds(answer.status, &body) {
            return body;
        }
        tokio::task::yield_now().await;
    }
    panic!("{target}: never")
}

fn is_busy(answer: &crate::common::Answer) {
    assert_eq!(answer.status, 429, "{}", answer.text());
    let problem = answer.json();
    assert_eq!(
        (&problem["quota"], &problem["retry_after_s"]),
        (&json!("busy"), &json!(1))
    );
    assert_eq!(answer.header("retry-after"), Some("1"));
}

// Property (`rank_from::same_answer_twice`): the same key and run give the same bytes, for a token and without one, in
// either form of the key, and after a restart of serve; the document is that of the walks of the core over the pairs of
// the run, 100 keys with no `limit` and at most 1,000. Source of truth: `core::rank::walks` over the pairs of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn same_answer_twice() {
    let db = crate::record::database().await;
    let run = wheel(41, 1_300);
    run.write(&db).await;
    let target = format!("/v1/rank?from={}", hex(0));
    let addr = direct(&db, WIDE).await;
    let first = get(addr, &target).await;
    let doc = first.ok();
    let npub = encode(&Input::Author(PubKey(key(0))));
    let again = [
        get(addr, &target).await,
        asked(addr, &format!("/v1/rank?from={npub}&limit=100"), READ).await,
        get(direct(&db, WIDE).await, &target).await,
    ];
    for answer in &again {
        assert_eq!(answer.body, first.body);
        assert_eq!(answer.header("etag"), first.header("etag"));
    }

    let pairs = run
        .pairs()
        .into_iter()
        .map(|(source, target)| Edge { source, target });
    let graph = OutGraph::from_pairs(1_300, pairs).unwrap();
    let nodes = run.by_node();
    let node = u32::try_from(nodes.binary_search(&key(0)).unwrap()).unwrap();
    let source = Source {
        node,
        key: PubKey(key(0)),
    };
    let visits = walks(&graph, source, 41, WALKS, NonZeroUsize::MIN, || true)
        .unwrap()
        .unwrap();
    let mut scores: Vec<(f64, &[u8; 32])> = (0..)
        .zip(&nodes)
        .map(|(n, key)| (visits.score(n), key))
        .collect();
    scores.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(a.1.cmp(b.1)));
    let of = |doc: &Value| -> Vec<(f64, String)> {
        let items = doc["items"].as_array().unwrap().iter();
        items
            .map(|i| {
                (
                    i["score"].as_f64().unwrap(),
                    i["pubkey"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let expected: Vec<(f64, String)> = scores.iter().map(|(s, k)| (*s, hex::encode(k))).collect();
    assert_eq!(of(&doc), expected[..100]);
    let all = get(addr, &format!("{target}&limit=1000")).await.ok();
    assert_eq!(of(&all), expected[..1_000]);
    assert_eq!(
        (&doc["run"]["run"], &doc["run"]["nodes"], &doc["walks"]),
        (&json!(41), &json!(1300), &json!(1_000_000))
    );

    for (wrong, field) in [
        ("&limit=1001", "limit"),
        ("&limit=0", "limit"),
        ("&cursor=e30", "cursor"),
        ("&min_rank=5", "min_rank"),
        (&*format!("&pubkey={npub}"), "pubkey"),
        ("&from=00", "from"),
    ] {
        let answer = get(addr, &format!("{target}{wrong}")).await;
        let problem = answer.json();
        assert_eq!(
            (answer.status, &problem["errors"][0]["field"]),
            (400, &json!(field)),
            "{problem}"
        );
    }
    let answer = get(addr, "/v1/rank?from=notakey").await;
    assert_eq!(
        (answer.status, &answer.json()["errors"][0]["field"]),
        (400, &json!("from"))
    );
    let answer = get(addr, &format!("{target}&as_of=2026-12-09")).await;
    assert_eq!(
        (answer.status, answer.json()["type"].clone()),
        (422, json!("/docs/problems#cut-not-kept"))
    );
}

// Property (`rank_from::third_request_429`): while two estimates run, a third gets `429 rate-limited` with the quota
// `busy` and the time to wait, with a token and without; the two get their answers, and then the places are free. A
// caller that goes away gives its place back. Source of truth: docs/spec/api.md#res-rank, the start value 2.
#[tokio::test(flavor = "multi_thread")]
async fn third_request_429() {
    let db = crate::record::database().await;
    wheel(41, 20).write(&db).await;
    let mut gate = Gate::new(&db).await;
    let addr = gate.serve(&db, WIDE).await;
    gate.open.send_replace(false);
    let target = |n| format!("/v1/rank?from={}", hex(n));
    // An estimate that comes again while no place is free.
    let waits = |n| {
        let target = target(n);
        tokio::spawn(async move {
            loop {
                let answer = get(addr, &target).await;
                if answer.status != 429 {
                    return answer;
                }
            }
        })
    };
    // A key outside the graph takes a place and waits for nothing: `404` with a free place, else `429`.
    let outside = target(99);
    let two = [waits(1), waits(2)];
    gate.came.wait_for(|came| *came == 1).await.unwrap();
    until(addr, &outside, |status, _| status == 429).await;
    is_busy(&get(addr, &target(3)).await);
    is_busy(&asked(addr, &target(3), OPS).await);
    let list = get(addr, "/v1/rank").await;
    assert_eq!(
        list.ok()["items"].as_array().unwrap().len(),
        20,
        "the list has no such places"
    );

    for request in two {
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
    }
    until(addr, &outside, |status, _| status == 404).await;
    let two = [waits(4), waits(5)];
    until(addr, &outside, |status, _| status == 429).await;
    gate.open.send_replace(true);
    for (n, request) in (4..).zip(two) {
        assert_eq!(request.await.unwrap().ok()["from"], hex(n));
    }
    until(addr, &target(3), |status, body| {
        status == 200 && body["from"] == hex(3)
    })
    .await;
    assert_eq!(*gate.came.borrow(), 1, "one read of the graph");
}

/// Takes the wait to the first ranking out of the refusal `doc`, from each field that says it: it counts down between two
/// requests. In one answer they say the same; the hour stays.
fn take_wait(doc: &mut Value) {
    let first = doc["first_count"].as_object_mut().unwrap();
    assert!(first["at_ms"].is_i64(), "{first:?}");
    let wait = first.remove("in_s").unwrap().as_u64().unwrap();
    let retry = doc.as_object_mut().unwrap().remove("retry_after_s");
    assert_eq!(retry, Some(json!(wait)));
    let in_words = age(wait * 1_000);
    for said in ["/detail", "/fix/0"] {
        let said = doc.pointer_mut(said).unwrap();
        let text = said.as_str().unwrap();
        assert!(text.contains(&in_words), "{text}: {in_words}");
        *said = text.replace(&in_words, "").into();
    }
}

// Property (`rank_from::not_in_graph_404`): a key that is no node gets "not in the graph of run N", and nobody reads the
// graph for it; with no converged run, and with no seeds, the answer is that of `/v1/rank`. A graph over the bound gets
// `503 rank-unavailable` with its need and the bound. Source of truth: docs/spec/api.md#res-rank.
#[tokio::test(flavor = "multi_thread")]
async fn not_in_graph_404() {
    let db = crate::record::database().await;
    let gate = Gate::new(&db).await;
    let addr = gate.serve(&db, WIDE).await;
    let from = format!("/v1/rank?from={}", hex(1));
    let same = async |addr, waits: bool| {
        let [mut from, mut list] = [
            get(addr, &from).await.json(),
            get(addr, "/v1/rank").await.json(),
        ];
        for doc in [&mut from, &mut list] {
            assert!(doc.as_object_mut().unwrap().remove("request_id").is_some());
            if waits {
                take_wait(doc);
            }
        }
        assert_eq!(from, list);
        from
    };
    let none = same(addr, true).await;
    assert_eq!(
        (&none["status"], &none["state"]),
        (&json!(503), &json!("no_converged_run"))
    );
    let seedless = crate::common::app(&db).await;
    let seedless = start(seedless, http::api(), web::base()).await;
    assert_eq!(same(seedless, false).await["what"], "ranking");

    wheel(41, 20).write(&db).await;
    let answer = get(addr, &format!("/v1/rank?from={}", hex(99))).await;
    let problem = answer.json();
    assert_eq!((answer.status, &problem["what"]), (404, &json!("author")));
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .starts_with("not in the graph of run 41"),
        "{problem}"
    );
    assert_eq!(*gate.came.borrow(), 0);

    // 20 nodes and 37 edges: 4 x (21 + 37) bytes, and twice 8 x 20 for the counters
    let need = 4 * (21 + 37) + 2 * 8 * 20;
    let answer = get(direct(&db, need - 1).await, &from).await;
    let problem = answer.json();
    assert_eq!(
        (answer.status, &problem["state"]),
        (503, &json!("over_memory_bound"))
    );
    assert_eq!(
        (
            &problem["over"]["need_bytes"],
            &problem["over"]["bound_bytes"],
            &problem["over"]["edges"]
        ),
        (&json!(need), &json!(need - 1), &json!(37))
    );
    assert_eq!(get(direct(&db, need).await, &from).await.status, 200);
}

// Property (`rank_from::new_run_new_graph`): while the graph of a new run is read, an answer names the run before it,
// with the bytes that it had; then the answers name the new one. Where the two graphs do not fit, the old one goes at the
// first request, and the next one waits for the new one. Source of truth: the numbers of the runs written here.
#[tokio::test(flavor = "multi_thread")]
async fn new_run_new_graph() {
    let db = crate::record::database().await;
    let old = wheel(41, 20);
    old.write(&db).await;
    let mut gate = Gate::new(&db).await;
    let addr = gate.serve(&db, WIDE).await;
    let target = format!("/v1/rank?from={}", hex(1));
    let before = get(addr, &target).await;
    assert_eq!(before.ok()["run"]["run"], 41);

    gate.open.send_replace(false);
    Ranking {
        run: 42,
        edges: old.edges[..19].to_vec(),
        ..old.clone()
    }
    .write(&db)
    .await;
    for _ in 0..3 {
        assert_eq!(get(addr, &target).await.body, before.body);
    }
    gate.came.wait_for(|came| *came == 2).await.unwrap();
    assert_eq!(get(addr, "/v1/rank").await.ok()["run"], 42);
    gate.open.send_replace(true);
    let after = until(addr, &target, |_, body| body["run"]["run"] == 42).await;
    // the spokes alone: the key 1 follows nobody
    assert_eq!(
        (
            &after["run"]["edges"],
            after["items"].as_array().unwrap().len()
        ),
        (&json!(19), 1)
    );
    assert_eq!(*gate.came.borrow(), 2);

    // One request of the new run can still walk over the old graph, which then goes before the new one is read.
    let narrow = direct(&db, 700).await;
    assert_eq!(get(narrow, &target).await.ok()["run"]["run"], 42);
    Ranking { run: 43, ..old }.write(&db).await;
    let last = get(narrow, &target).await.ok();
    assert!(
        [42, 43].contains(&last["run"]["run"].as_u64().unwrap()),
        "{last}"
    );
    assert_eq!(get(narrow, &target).await.ok()["run"]["run"], 43);
}
