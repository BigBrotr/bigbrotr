//! The coverage of the history (docs/spec/web.md#coverage), over a socket.

use bigbrotr_serve::{http, web};

use crate::common::{OPS, app, asked, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::world;

/// The words of the cells of each row of the table in `block`.
fn rows(page: &[Tag], block: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<Tag>> = Vec::new();
    for tag in within(page, block) {
        match tag.name.as_str() {
            "tr" => rows.push(Vec::new()),
            _ => rows
                .last_mut()
                .into_iter()
                .for_each(|row| row.push(tag.clone())),
        }
    }
    let cells = |row: &Vec<Tag>| -> Vec<String> {
        let row = row.split(|tag| tag.name == "/tr").next().unwrap();
        let cells = row.split(|tag| tag.name == "/td");
        let words = cells.map(|cell| said(cell).trim().to_owned());
        words.filter(|words| !words.is_empty()).collect()
    };
    // the first row is the head
    rows.iter().skip(1).map(cells).collect()
}

// Property (`web::coverage_parts_add_up`): each month of the page has the five parts of the document, which add up to
// its collected relays, in its cells and in its meter; each relay and method of the document has its row in the same
// order, with its share. Source of truth: the two documents of `/v1/coverage`.
#[tokio::test]
async fn coverage_parts_add_up() {
    let db = world().await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let page = asked(addr, "/coverage", OPS).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let page = tags(page.text());

    let months = asked(addr, "/v1/coverage?by=month&limit=12", OPS)
        .await
        .ok();
    let items = months["items"].as_array().unwrap();
    assert!(!items.is_empty(), "{months}");
    let shown = rows(&page, "months");
    let meters: Vec<&Tag> = page.iter().filter(|t| t.is("meter")).collect();
    assert_eq!((shown.len(), meters.len()), (items.len(), items.len()));
    let mut rest = within(&page, "months");
    for (item, cells) in items.iter().zip(&shown) {
        let number = |field: &str| item[field].as_u64().unwrap();
        let parts = [
            "relays_covered",
            "partial",
            "refused",
            "paused",
            "not_asked",
        ]
        .map(number);
        assert_eq!(parts.iter().sum::<u64>(), number("relays_collected"));
        assert_eq!(
            cells[0].replace(" low coverage", ""),
            item["month"].as_str().unwrap()
        );
        let wanted: Vec<String> = [number("relays_collected")]
            .iter()
            .chain(&parts)
            .map(u64::to_string)
            .collect();
        assert_eq!(cells[1..7], wanted, "{item}");
        // the boxes of the meter that follows are the parts that are not zero
        let meter = rest.iter().position(|t| t.is("meter")).unwrap();
        rest = &rest[meter + 1..];
        let boxes = rest.iter().take_while(|t| t.name != "/div");
        let titles: Vec<&str> = boxes.filter_map(|t| t.get("title")).collect();
        let names = ["covered", "partly", "refused", "paused", "not asked"];
        let wanted: Vec<String> = names
            .iter()
            .zip(parts)
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("{name} {n}"))
            .collect();
        assert_eq!(titles, wanted, "{item}");
    }

    let relays = asked(addr, "/v1/coverage", OPS).await.ok();
    let items = relays["items"].as_array().unwrap();
    assert!(!items.is_empty(), "{relays}");
    let shown = rows(&page, "relays");
    assert_eq!(shown.len(), items.len());
    for (item, cells) in items.iter().zip(&shown) {
        assert_eq!(cells[0], item["relay"].as_str().unwrap());
        assert_eq!(cells[1], item["method"].as_str().unwrap());
    }

    // one filter is one link away, and the parameters are those of the document
    let links: Vec<&str> = within(&page, "relays")
        .iter()
        .filter_map(|t| t.get("href"))
        .collect();
    assert!(links.contains(&"/coverage?method=neg"), "{links:?}");
    let neg = asked(addr, "/coverage?method=neg", OPS).await;
    let doc = asked(addr, "/v1/coverage?method=neg", OPS).await.ok();
    assert_eq!(
        rows(&tags(neg.text()), "relays").len(),
        doc["items"].as_array().unwrap().len()
    );
    assert_eq!(
        asked(addr, "/coverage?method=live&x=1", OPS).await.status,
        400
    );
}
