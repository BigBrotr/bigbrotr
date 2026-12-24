//! The interface and the API as a reader without a token gets them: every statement goes as `reader_public`, whose profile
//! holds the limits and refuses each setting (docs/spec/api.md#access).

use std::sync::Arc;

use bigbrotr_serve::http::{self, App};
use bigbrotr_serve::web;

use crate::common::{HOUR, READ, access, asked, get, installation, query, start, visitor};
use crate::recorded::AUTHOR;
use crate::story::{LIST, NOTE, id, story};

// Property: a reader without a token gets every page and every resource that a token of the scope `read` gets. Source of
// truth: docs/spec/api.md#access (what `public` mode opens) and the rows of `story`.
#[tokio::test]
async fn every_read_without_a_token() {
    let db = story("mara", "a text").await;
    crate::author::listed(&db).await;
    let operator = query(&db, &db.reader().await).await;
    let anonymous = query(&db, &visitor(&db).await).await;
    let about = installation(&db.postgres_url()).await;
    let app = Arc::new(App::public(access(), operator, anonymous, about).limited(HOUR));
    let addr = start(app, http::api(), web::pages()).await;

    let (note, list) = (id(NOTE), id(LIST));
    let relay = "/v1/relays/wss/r1.example";
    let mut targets: Vec<String> = [
        "/",
        "/map",
        "/coverage",
        "/events",
        "/events?kinds=1&since=2026-11-01",
        "/events?relay=wss://r1.example",
        "/about",
        "/sitemap.xml",
        "/v1",
        "/v1/meta",
        "/v1/relays",
        "/v1/relays?sort=events_30d",
        "/v1/relays/counts?by=network",
        "/v1/coverage",
        "/v1/events",
        "/v1/events?sort=arrived_ms",
        "/v1/events/count",
        "/v1/events/count?by=kind",
        "/v1/stats/events",
        "/v1/stats/replication",
        "/v1/stats/authors",
        "/v1/stats/deletions",
        "/v1/stats/overlap",
        "/v1/stats/relays/wss/r1.example",
    ]
    .map(str::to_owned)
    .to_vec();
    targets.extend(["", "/-/checks", "/-/sessions", "/-/nip11"].map(|of| format!("{relay}{of}")));
    for event in [&note, &list] {
        targets.push(format!("/events/{event}"));
        targets.push(format!("/v1/events/{event}"));
    }
    targets.push(format!("/v1/events/{note}/relays"));
    targets.push(format!("/v1/events?ids={note}"));
    targets.push(format!("/v1/events?authors={AUTHOR}&kinds=1"));
    targets.push(format!("/v1/resolve?q={note}"));
    targets.push(format!("/v1/authors/{AUTHOR}"));
    // the page of a key stands at its npub
    let author = get(addr, &format!("/authors/{AUTHOR}")).await;
    targets.push(author.header("location").unwrap().to_owned());
    for target in &targets {
        let read = asked(addr, target, READ).await;
        let nobody = get(addr, target).await;
        let both = (read.status, nobody.status);
        assert_eq!(both, (200, 200), "{target}: {}", nobody.text());
    }
}
