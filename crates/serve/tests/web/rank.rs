//! `/rank` (docs/spec/web.md#rank): no position without the run over it, each name as text beside its key, and one sentence in
//! the place of a ranking that is not there. Over a socket.

use std::net::SocketAddr;
use std::sync::Arc;

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{AccessMode, thousands};
use bigbrotr_core::nip19::{Input, encode};
use bigbrotr_query::meta::About;
use bigbrotr_serve::http::App;
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use serde_json::Value;

use crate::common::{
    HOUR, OPS, access, asked, get, installation, query, start, visitor, without_postgres,
};
use crate::links::kinds_without_a_link;
use crate::markup::{Tag, tags, within};
use crate::questions::{links, rows, words};
use crate::recorded::world_with;
use crate::story::story;
use crate::world::ch;

const WIDE: u64 = 1 << 26;
/// The name that the author of the story gives itself.
const NAME: &str = "<b>mara</b> \u{202e}aram";

/// The key `n`; 0 is the author of the story.
fn key(n: u16) -> [u8; 32] {
    let mut key = [0x11; 32];
    if n > 0 {
        key[..2].copy_from_slice(&n.to_be_bytes());
    }
    key
}

fn npub(n: u16) -> String {
    encode(&Input::Author(PubKey(key(n))))
}

/// `n` keys with the author as the seed: it follows every other one, and each of them the next.
pub(crate) fn ranking(run: u32, n: u16) -> Ranking {
    let keys = (0..n).map(|i| Ranked {
        pubkey: key(i),
        score: 1.0 / (f64::from(i) + 2.0) / 4.0,
        rank: u8::try_from(100_u16.saturating_sub(i * 3)).unwrap(),
    });
    let spokes = (1..n).map(|i| (key(0), key(i)));
    let rim = (1..n - 1).map(|i| (key(i), key(i + 1)));
    Ranking::of(run, keys.collect(), spokes.chain(rim).collect())
}

/// A public serve with seeds and `bound` bytes for the walks. Its installation is as `change` leaves it.
pub(crate) async fn serve(db: &TempDb, bound: u64, change: impl Fn(&mut About)) -> SocketAddr {
    let operator = Box::pin(query(db, &db.reader().await)).await.ranking(true);
    let anonymous = Box::pin(query(db, &visitor(db).await)).await.ranking(true);
    let mut installation = Box::pin(installation(&db.postgres_url())).await;
    installation.about.access_mode = AccessMode::Public;
    change(&mut installation.about);
    let app = App::public(access(), operator, anonymous, installation);
    let app = Arc::new(app.limited(HOUR).walking(bound));
    start(app, http::api(), web::with_api(web::pages())).await
}

async fn page(addr: SocketAddr, target: &str) -> Vec<Tag> {
    let answer = asked(addr, target, OPS).await;
    assert_eq!(answer.status, 200, "{target}: {}", answer.text());
    let bytes = answer.text().len();
    assert!(bytes < 100_000, "{target}: {bytes} bytes");
    tags(answer.text())
}

fn main(page: &[Tag]) -> String {
    words(within(page, "main"))
}

/// The document that the page names.
async fn document(addr: SocketAddr, page: &[Tag]) -> Value {
    let cite = links(within(page, "cite"));
    let json = cite
        .into_iter()
        .find(|href| href.starts_with("/v1/rank"))
        .unwrap();
    asked(addr, json, OPS).await.ok()
}

/// The answer of the ranking in the catalogue of the statistics, for a visitor and for a token the same.
async fn in_the_catalogue(addr: SocketAddr) -> String {
    let of = |page: &[Tag]| {
        let rows = rows(page, "questions");
        let row = (rows.into_iter()).find(|row| row[0] == "Ranking: which keys the seeds trust");
        row.unwrap()[1].clone()
    };
    let own = of(&page(addr, "/stats").await);
    assert_eq!(of(&tags(get(addr, "/stats").await.text())), own);
    own
}

/// The rows of the page are the items of `doc`: the key short, the name as text, the score with three figures.
fn has_items(page: &[Tag], doc: &Value) {
    let shown = rows(page, "keys");
    let items = doc["items"].as_array().unwrap();
    assert_eq!(shown.len(), items.len());
    for (row, item) in shown.iter().zip(items) {
        let n = |field: &str| thousands(item[field].as_u64().unwrap());
        assert_eq!(row[..2], [n("position"), n("rank")], "{item}");
        let hex = item["pubkey"].as_str().unwrap();
        let npub = encode(&Input::Author(PubKey(
            hex::decode(hex).unwrap().try_into().unwrap(),
        )));
        let (head, tail) = row[2].split_once('…').unwrap();
        assert!(npub.starts_with(head) && npub.ends_with(tail), "{row:?}");
        let name = item["name"]
            .as_str()
            .unwrap_or("no name here")
            .replace('\u{202e}', "\\u{202e}");
        assert_eq!(row[3], name, "{item}");
        assert_eq!(
            row[4],
            format!("{:.2e}", item["score"].as_f64().unwrap()),
            "{item}"
        );
        if !item["followers"].is_null() {
            assert_eq!(row[5], n("followers"), "{item}");
        }
    }
}

// Property (`web::rank_page`): for a visitor and for a token the run stands before the keys: its cut, its seeds with their
// names, its graph, and the sentence that it is an opinion; then the keys of the document by position, each with the key and the
// name that its holder gives it, as text that does nothing; a key with no stored name says so. Every link answers. Source
// of truth: the document that the page names, over the same socket, and docs/spec/web.md#rank.
#[tokio::test]
async fn the_run_stands_over_its_keys() {
    let db = story(NAME, "text").await;
    ranking(412, 60).write(&db).await;
    let addr = serve(&db, WIDE, |_| {}).await;
    let own = page(addr, "/rank").await;
    let doc = document(addr, &own).await;
    has_items(&own, &doc);
    assert_eq!(rows(&own, "keys").len(), 25);
    let alone = kinds_without_a_link(&own);
    assert!(alone.is_empty(), "{alone:?}");
    assert!(links(&own).contains(&"/kinds/3"));
    assert_eq!(doc["items"][0]["name"], NAME);
    assert!(
        own.iter()
            .all(|tag| tag.name != "b" || !tag.text.contains("mara"))
    );
    let visitor = get(addr, "/rank").await;
    let visitor = tags(visitor.text());
    assert_eq!(rows(&visitor, "keys"), rows(&own, "keys"));
    // in the catalogue too the key stands first, and its name beside it as text
    let first = format!(
        "{} is the first of {} keys, and names itself <b>mara</b> \\u{{202e}}aram",
        rows(&own, "keys")[0][2],
        thousands(doc["nodes"].as_u64().unwrap())
    );
    assert_eq!(in_the_catalogue(addr).await, first);

    let text = main(&own);
    let n = |field: &str| thousands(doc[field].as_u64().unwrap());
    let mut from = 0;
    for part in [
        "Ranking".to_owned(),
        "It is an opinion of the seeds.".to_owned(),
        "Run 412counted to 2026-12-09".to_owned(),
        format!("seed{} <b>mara</b> \\u{{202e}}aram", npub(0)),
        format!(
            "keys in the graph{}{} with a stored follow list, {} with no follow that is known here",
            n("nodes"),
            n("listed"),
            n("dangling")
        ),
        format!("follows{}", n("edges")),
        "over a key at random".to_owned(),
        doc["seeds_hash"].as_str().unwrap().to_owned(),
        "Keys by position".to_owned(),
        "The place of one key".to_owned(),
        "The ranking from another key".to_owned(),
    ] {
        let at = text[from..].find(&part);
        from += at.unwrap_or_else(|| panic!("{part}, after {from}: {text}")) + part.len();
    }
    assert!(!text.contains("NIP-85 assertions"), "{text}");
    // an icon is a part of the page itself
    let ways: Vec<String> = links(within(&own, "main"))
        .into_iter()
        .filter(|href| !href.starts_with('#'))
        .map(str::to_owned)
        .collect();
    for href in &ways {
        let answer = asked(addr, href.split('#').next().unwrap(), OPS).await;
        // the follows name keys that have no event here
        let is_there =
            answer.status == 200 || answer.status == 404 && href.starts_with("/authors/");
        assert!(is_there, "{href}: {}: {}", answer.status, answer.text());
    }
    let next = ways.iter().find(|href| href.contains("cursor=")).unwrap();
    let second = page(addr, next).await;
    has_items(&second, &document(addr, &second).await);
    assert_eq!(rows(&second, "keys").len(), 25);
    let most = page(addr, "/rank?min_rank=90").await;
    has_items(&most, &document(addr, &most).await);
    assert_eq!(rows(&most, "keys").len(), 4);

    let one = page(addr, &format!("/rank?pubkey={}", npub(7))).await;
    has_items(&one, &document(addr, &one).await);
    assert_eq!(rows(&one, "keys")[0][0], "8");
    let gone = page(addr, &format!("/rank?pubkey={}", npub(999))).await;
    let text = main(&gone);
    assert!(
        text.contains("not in the graph of run 412") && text.contains("Keys by position"),
        "{text}"
    );
    let wrong = asked(addr, "/rank?pubkey=mara", OPS).await;
    assert_eq!(wrong.status, 400);
    assert!(wrong.text().contains("The place of one key"));
    // a form sends its empty field
    let empty = asked(addr, "/rank?pubkey=", OPS).await;
    assert_eq!(
        (empty.status, empty.header("location")),
        (303, Some("/rank"))
    );
}

// Property (`web::rank_page`): with NIP-85 on, the page has the service key of the run, where the assertions go, and their
// number, which is that of the keys over the floor. Source of truth: docs/spec/web.md#rank and docs/spec/nip85.md#signing.
#[tokio::test]
async fn a_served_ranking_names_its_service_key() {
    let db = world_with(&[]).await;
    ranking(412, 20).write(&db).await;
    let service = "INSERT INTO rank_runs SELECT * REPLACE (unhex(repeat('5e', 32)) AS service_key, now64(3) AS ended) FROM rank_runs";
    ch(&db, service).await;
    for ((served, pushed), words) in [
        ((true, false), "where they goserved"),
        (
            (true, true),
            "where they goserved, and pushed to other relays",
        ),
        ((false, true), "where they gopushed to other relays"),
    ] {
        let addr = serve(&db, WIDE, |about| {
            (about.nip85, about.nip85_served, about.nip85_relays) = (true, served, pushed);
        })
        .await;
        let page = page(addr, "/rank").await;
        let doc = document(addr, &page).await;
        let text = main(&page);
        for part in [
            words.to_owned(),
            doc["service_key"].as_str().unwrap().to_owned(),
            format!("stored assertions{}", doc["floor"]),
        ] {
            assert!(text.contains(&part), "{part}: {text}");
        }
    }
}

// Property (`web::rank_page`): where a follow list can be stored without its tags no key has a number of followers, never a 0, and
// one line says why; the ranks stand. Source of truth: the levels written here, docs/spec/statistics.md#not-known.
#[tokio::test]
async fn followers_that_are_not_known_say_so() {
    let db = world_with(&[]).await;
    ranking(412, 20).write(&db).await;
    let was_meta = "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                    (1, 'all', '{\"default\":\"full\",\"3\":\"meta\"}', 0), (2, 'all', '{\"default\":\"full\"}', 0)";
    ch(&db, was_meta).await;
    let addr = serve(&db, WIDE, |_| {}).await;
    let page = page(addr, "/rank").await;
    let doc = document(addr, &page).await;
    assert_eq!(doc["missing"]["items.followers"], "not_measured", "{doc}");
    has_items(&page, &doc);
    let shown = rows(&page, "keys");
    assert!(shown.iter().all(|row| row[5] == "–"), "{shown:?}");
    let text = main(&page);
    let why = "The followers are not known: not measured here.";
    assert!(text.contains(why), "{text}");
}

// Property (`web::rank_from_field`): the ranking from another key has the items of its document, says that it is an estimate and
// of how many walks, and names the run of its graph; a key outside the graph says so over the ranking of the seeds, and a key
// that cannot be read is written back. Source of truth: the document of `/v1/rank?from=`, and docs/spec/web.md#rank.
#[tokio::test(flavor = "multi_thread")]
async fn another_key_has_an_estimate() {
    let db = story(NAME, "text").await;
    ranking(412, 20).write(&db).await;
    let addr = serve(&db, WIDE, |_| {}).await;
    let own = page(addr, &format!("/rank?from={}", npub(0))).await;
    has_items(&own, &document(addr, &own).await);
    let text = main(&own);
    for part in [
        "estimate by 1,000,000 random paths",
        "over the graph of run 412: 20 keys",
        "the ranking of the seeds",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("Keys by position"), "{text}");
    let gone = page(addr, &format!("/rank?from={}", npub(999))).await;
    let text = main(&gone);
    assert!(
        text.contains("not in the graph of run 412") && text.contains("Keys by position"),
        "{text}"
    );
    for wrong in [
        "/rank?from=abc",
        &format!("/rank?from={}&min_rank=5", npub(0)),
    ] {
        let answer = asked(addr, wrong, OPS).await;
        assert_eq!(answer.status, 400, "{wrong}");
        assert!(
            answer.text().contains("The ranking from another key"),
            "{wrong}"
        );
    }
}

// Property (`web::rank_page`): with no ranking one notice says why, with what to do, and there is no table and no position: no
// seeds, no run yet, a last run that did not converge, and a graph over the bound with its counts, its need and the bound.
// Source of truth: docs/spec/web.md#rank and #states.
#[tokio::test]
async fn no_ranking_says_why() {
    let db = world_with(&[]).await;
    let none = crate::questions::open(&db).await;
    let addr = serve(&db, WIDE, |_| {}).await;
    let says = async |addr, target: &str, parts: &[&str]| {
        let page = page(addr, target).await;
        let text = main(&page);
        for part in parts {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(rows(&page, "main").is_empty(), "{text}");
        assert!(
            !text.contains("Keys by position") && !text.contains("The place of one key"),
            "{text}"
        );
    };
    says(
        none,
        "/rank",
        &[
            "No ranking",
            "Ways forward:",
            "set [rank] seeds in bigbrotr.toml, for example your own key",
        ],
    )
    .await;
    assert_eq!(in_the_catalogue(none).await, "no ranking: no seeds");
    says(addr, "/rank", &["No ranking can be given yet"]).await;
    let waits = "no ranking yet: no run has ended with scores that stopped changing";
    assert_eq!(in_the_catalogue(addr).await, waits);
    let failed = Ranking {
        converged: false,
        ..ranking(3, 20)
    };
    failed.write(&db).await;
    let parts = [
        "No ranking can be given yet",
        "The last run: 3, counted to 2026-12-09",
        "the scores still changed after 41 passes",
    ];
    says(addr, "/rank", &parts).await;
    assert_eq!(in_the_catalogue(addr).await, waits);

    ranking(4, 20).write(&db).await;
    let small = serve(&db, 100, |_| {}).await;
    let from = format!("/rank?from={}", npub(0));
    let parts = [
        "The follow graph is over the memory bound",
        "keys20",
        "follows37",
        "need552 B",
        "bound100 B",
        "larger memory",
    ];
    says(small, &from, &parts).await;
}

// Property (`web::rank_page`): with no ranking and a run that failed the page says that the count failed, why, since when and
// the next try, and never that no run has converged; about says the same in one line, and the row of the catalogue
// with the reason. With a ranking in force the keys stand
// under a notice with the same clause. Source of truth: docs/spec/statistics.md#failed, docs/spec/web.md#states, the row
// of maintain written here.
#[tokio::test]
async fn a_run_that_failed_is_said() {
    let db = world_with(&[]).await;
    let addr = serve(&db, WIDE, |_| {}).await;
    let failed = "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', now(), \
                  '{\"rank\": {\"state\": \"failed\", \"in_force\": null, \"last\": null, \"over\": null, \"due_ms\": null}, \
                    \"failed\": [{\"table\": \"rank\", \"waits_for\": null, \"why\": \"memory\", \"months\": [], \"tries\": 3, \
                      \"reason\": \"there was not enough memory for it\", \"since_ms\": 1796785200000, \
                      \"tried_ms\": 1796792820000, \"next_ms\": 4076008200000}]}') \
                  ON CONFLICT (role) DO UPDATE SET fields = excluded.fields";
    db.postgres().batch_execute(failed).await.unwrap();
    let clause = "rank failed: there was not enough memory for it";
    let none = page(addr, "/rank").await;
    let text = main(&none);
    for part in [
        "The count of the ranking failed",
        clause,
        "3 tries since 2026-12-09 03:00 UTC",
        "2099-03-01 00:30 UTC",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(
        !text.contains("still changed") && rows(&none, "main").is_empty(),
        "{text}"
    );
    let row = in_the_catalogue(addr).await;
    assert!(
        row.contains("no ranking: the count of it failed, and it is tried again"),
        "{row}"
    );
    assert!(
        row.contains(clause) && row.contains("3 tries since"),
        "{row}"
    );
    let about = main(&page(addr, "/about").await);
    assert!(
        about.contains("no ranking: the count of it failed, and it is tried again"),
        "{about}"
    );

    ranking(412, 20).write(&db).await;
    let ranked = page(addr, "/rank").await;
    let text = main(&ranked);
    assert!(
        text.contains("The last count of these numbers failed") && text.contains(clause),
        "{text}"
    );
    assert!(!rows(&ranked, "keys").is_empty(), "{text}");

    // nobody makes the next try once maintain is stopped: the failure stays, and the time of the try goes
    let stopped = "UPDATE role_status SET state = 'stopped' WHERE role = 'maintain'";
    db.postgres().batch_execute(stopped).await.unwrap();
    let text = main(&page(addr, "/rank").await);
    for part in [clause, "Nothing is counted now", "Maintain does not run."] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("2099-03-01"), "{text}");
}

// Property (`web::an_unknown_failure_is_said`): a page with numbers of the statistics, of a question, of a kind, of all kinds
// or of the ranking, says that nobody knows now whether their last count failed, each with the numbers that it had and the
// one cause: maintain was stopped, or gives no sign, or has not read the state of its jobs, or PostgreSQL is gone. A role
// that does not run is never a database that does not answer. Once maintain says that none failed it says nothing. Source of
// truth: the page of before, and what the test does to each of the two.
#[tokio::test]
async fn an_unknown_failure_is_said() {
    let db = world_with(&[]).await;
    ranking(412, 20).write(&db).await;
    let maintain = "INSERT INTO role_status (role, at, state, since, fields) \
                    VALUES ('maintain', now(), 'running', now(), '{\"failed\": []}') \
                    ON CONFLICT (role) DO UPDATE SET fields = role_status.fields || excluded.fields";
    db.postgres().batch_execute(maintain).await.unwrap();
    let addr = serve(&db, WIDE, |_| {}).await;
    let causes = [
        "Maintain does not run. The numbers here are right",
        "Maintain has not read the state of its jobs yet. The numbers here are right",
        "PostgreSQL does not answer. The numbers here are right",
    ];
    // the last two pages need PostgreSQL for more than this
    let targets = [
        "/stats/events",
        "/kinds",
        "/kinds/1",
        "/stats/overlap",
        "/rank",
    ];
    let read = async |targets: &[&str], cause: Option<usize>| {
        let mut numbers = Vec::new();
        for target in targets {
            let page = page(addr, target).await;
            let text = main(&page);
            for (i, says) in causes.iter().enumerate() {
                let times = usize::from(cause == Some(i));
                assert_eq!(text.matches(says).count(), times, "{target}: {text}");
            }
            let of_page = rows(&page, "main");
            assert!(!of_page.is_empty(), "{target}: {text}");
            numbers.push(of_page);
        }
        numbers
    };
    let known = read(&targets, None).await;
    for (now, cause) in [
        ("state = 'stopped'", 0),
        ("state = 'running', at = now() - interval '11 min'", 0),
        ("at = now(), fields = fields - 'failed'", 1),
    ] {
        let sql = format!("UPDATE role_status SET {now} WHERE role = 'maintain'");
        db.postgres().batch_execute(&sql).await.unwrap();
        assert_eq!(read(&targets, Some(cause)).await, known, "{now}");
    }
    without_postgres(&db).await;
    assert_eq!(read(&targets[..3], Some(2)).await, known[..3]);
}
