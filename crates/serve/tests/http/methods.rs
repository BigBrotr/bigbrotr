//! `/docs/methods` over a socket: how each number of the statistics is counted (docs/spec/api.md#resources).

use bigbrotr_serve::http;
use bigbrotr_serve::web;
use serde_json::Value;

use crate::api::answer;
use crate::common::{app, get, start};
use crate::recorded::world;

/// The text of a page: no tag, and each character that the template wrote as a reference.
fn text(html: &str) -> String {
    let mut out = String::new();
    let mut parts = html.split('<');
    out.push_str(parts.next().unwrap());
    for part in parts {
        out.push_str(part.split_once('>').unwrap().1);
    }
    let references = [
        ("&#34;", "\""),
        ("&#39;", "'"),
        ("&#60;", "<"),
        ("&#62;", ">"),
    ];
    let read = |text: String, (from, to): (&str, &str)| text.replace(from, to);
    references.into_iter().fold(out, read).replace("&#38;", "&")
}

// Property (`methods::one_block_per_question`): the page has one block for each question of `/v1/stats`, with its
// sentence, its parameters and its views, one for the headline numbers and one for the ranking, and no other; the
// `links.methods` of an answer and the `methods` of a refused cut that no SQL recipe answers each lead to a block. The
// page needs no token and no engine. Source of truth: docs/spec/api.md#resources, the document `/v1/stats` and the
// answers of the fixture.
#[tokio::test]
async fn one_block_per_question() {
    let db = world().await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::base())).await;
    let page = get(addr, "/docs/methods").await;
    assert_eq!(page.status, 200, "{}", page.text());
    let blocks: Vec<(&str, String)> = page
        .text()
        .split("<section class=\"prob\" ")
        .skip(1)
        .map(|block| {
            let id = block.split("id=\"").nth(1).unwrap();
            let block = block.split("</section>").next().unwrap();
            (id.split('"').next().unwrap(), text(&format!("<{block}")))
        })
        .collect();
    let named = |word: &str| {
        let mut of = blocks.iter().filter(|(id, _)| *id == word);
        let (_, block) = of.next().unwrap_or_else(|| panic!("no block of {word}"));
        assert!(of.next().is_none(), "two blocks of {word}");
        block
    };

    let index = answer(addr, "/v1/stats").await.ok();
    let questions = index["items"].as_array().unwrap();
    for question in questions {
        let word = question["question"].as_str().unwrap();
        let block = named(word);
        let texts = |key: &str| question[key].as_array().unwrap().iter();
        let params = texts("params").map(|param| param["name"].as_str().unwrap());
        let views = texts("views").map(|view| view.as_str().unwrap());
        for said in [question["meaning"].as_str().unwrap()]
            .into_iter()
            .chain(params)
            .chain(views)
        {
            assert!(block.contains(said), "{word} has no {said}: {block}");
        }
    }
    for beside in ["summary", "rank"] {
        assert!(named(beside).contains("Counts"), "{beside}");
    }
    assert_eq!(blocks.len(), questions.len() + 2);

    let leads = |path: &Value| {
        let path = path.as_str().unwrap();
        named(path.strip_prefix("/docs/methods#").unwrap());
    };
    for target in [
        "/v1/stats/replication?count_by=content_groups&as_of=2026-11-01",
        "/v1/stats/author-volume?as_of=2026-11-01",
        "/v1/stats/deletion-compliance?as_of=2026-11-01",
        "/v1/stats/no-holder-left?as_of=2026-11-01",
        "/v1/stats/selective-absence?as_of=2026-11-01",
        "/v1/stats/relay-reach?as_of=2026-11-01",
        "/v1/stats/relay-census?as_of=2026-11-01",
        "/v1/stats/one-group?as_of=2026-11-01",
    ] {
        let refused = answer(addr, target).await;
        assert_eq!(refused.status, 422, "{target}: {}", refused.text());
        let refusal = refused.json();
        assert!(refusal["methods"].is_string(), "{target}: {refusal}");
        leads(&refusal["methods"]);
    }
    leads(&answer(addr, "/v1/stats/summary").await.ok()["links"]["methods"]);
}
