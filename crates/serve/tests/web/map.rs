//! The relays by country and network (docs/spec/web.md#map), over a socket. The page with no geo database is tested
//! beside its template.

use std::sync::Arc;
use std::time::SystemTime;

use axum::routing::get as on_get;
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;

use crate::common::{OPS, asked, private, query, start};
use crate::markup::{said, tags, within};
use crate::recorded::canon_loader;
use crate::world;

// Property (`web::map_cdn_apart`): the relays behind a CDN are in no country, those on Tor and those with no address have
// none, and each country has its relays with their distinct addresses, and leads to them where the pages have a list of
// relays. Source of truth: the rows of `world::placed`.
#[tokio::test]
async fn map_cdn_apart() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    world::placed(&db, bigbrotr_core::unix_ms(SystemTime::now())).await;
    let mut app = private(&db, query(&db, "bigbrotr").await).await;
    let serve = Arc::get_mut(&mut app).unwrap();
    serve.installation.about.geo = true;
    let has_list = web::pages().mounted().has("/relays");
    let mut pages = web::pages();
    if !has_list {
        pages = pages.public("/relays", on_get(async || ""));
    }
    let addr = start(app, http::api(), pages).await;

    let answer = asked(addr, "/map?scope=known", OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let words = |id: &str| {
        let text = said(within(&page, id));
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    // 1, 2 and 3 in Germany, 4 and 5 in the United States; `said` joins the cells of a row
    let countries = words("countries");
    for row in ["1 DE360.0 %", "2 US240.0 %", "1 relay has no place"] {
        assert!(countries.contains(row), "{row}: {countries}");
    }
    let numbers = words("numbers");
    assert!(numbers.contains("DE33US22"), "{numbers}");
    // 6 and 7 are behind one address
    let answer = words("main");
    for part in [
        "2 countries have a known relay",
        "60.0 % of the relays with a place are in DE",
        "2 behind a CDN, on 1 address, in no country",
    ] {
        assert!(answer.contains(part), "{part}: {answer}");
    }
    let networks = words("networks");
    for row in ["clearnet851", "tor11–", "all networks961"] {
        assert!(networks.contains(row), "{row}: {networks}");
    }
    let of_germany = page.iter().filter_map(|tag| tag.get("href"));
    let of_germany = of_germany.filter(|href| href.contains("country=DE"));
    assert_eq!(
        of_germany.collect::<Vec<_>>(),
        ["/relays?country=DE&scope=known"]
    );

    assert_eq!(asked(addr, "/map?scope=all", OPS).await.status, 400);
}
