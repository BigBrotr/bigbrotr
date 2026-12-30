//! The relays by country and network (docs/spec/web.md#map), over a socket. The page with no geo database is tested
//! beside its template.

use std::sync::Arc;
use std::time::SystemTime;

use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;

use crate::common::{OPS, app, asked, private, query, start};
use crate::markup::{said, tags, within};
use crate::questions::answer_of;
use crate::recorded::canon_loader;
use crate::world;

// Property (`web::map_cdn_apart`): the relays behind a CDN are in no country, those on Tor and those with no address have
// none, and each country has its relays with their distinct addresses, and leads to them in the list of relays. Source of truth: the rows of `world::placed`.
#[tokio::test]
async fn map_cdn_apart() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    world::placed(&db, bigbrotr_core::unix_ms(SystemTime::now())).await;
    let mut app = private(&db, query(&db, "bigbrotr").await).await;
    let serve = Arc::get_mut(&mut app).unwrap();
    serve.installation.about.geo = true;
    let addr = start(app, http::api(), web::pages()).await;

    let answer = asked(addr, "/map?scope=known", OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    let page = tags(answer.text());
    let words = |id: &str| {
        let text = said(within(&page, id));
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    // 1, 2 and 3 in Germany, 4 and 5 in the United States; `said` joins the cells of a row
    let countries = words("countries");
    for row in [
        "1 Germany (DE)360.0 %",
        "2 United States (US)240.0 %",
        "1 relay has no place",
    ] {
        assert!(countries.contains(row), "{row}: {countries}");
    }
    let numbers = words("numbers");
    assert!(
        numbers.contains("Germany (DE)33United States (US)22"),
        "{numbers}"
    );
    // 6 and 7 are behind one address
    let answer = words("main");
    for part in [
        "2 countries have a known relay",
        "60.0 % of the relays with a place: Germany (DE)",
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

    // the census has ended no day
    let days = words("answered");
    assert!(
        days.contains("Relays that answered, by network: not yet"),
        "{days}"
    );

    assert_eq!(asked(addr, "/map?scope=all", OPS).await.status, 400);

    // the catalogue of the questions names the first country, out of the relays that have a place
    let counts = "/v1/relays/count?by=country&network=clearnet";
    let counts = asked(addr, counts, OPS).await.ok();
    let items = counts["items"].as_array().unwrap();
    let of = |place: &str| {
        let item = items.iter().find(|item| item["value"] == place);
        item.unwrap()["relays"].as_u64().unwrap()
    };
    let (most, other) = (of("DE"), of("US"));
    assert!(most > other, "{counts}");
    let said = format!(
        "DE has the most: {most} of {} {} relays with a place",
        most + other,
        counts["scope"].as_str().unwrap()
    );
    let stats = tags(asked(addr, "/stats", OPS).await.text());
    let answer = answer_of(&stats, "Relays by country and network: where they are");
    assert_eq!(answer, said, "{counts}");

    // the registry still has the places when the configuration names no geo database: the map shows none, and so does the
    // catalogue
    let app = private(&db, query(&db, "bigbrotr").await).await;
    let addr = start(app, http::api(), web::pages()).await;
    let stats = tags(asked(addr, "/stats", OPS).await.text());
    let answer = answer_of(&stats, "Relays by country and network: where they are");
    assert!(answer.starts_with("clearnet has the most: "), "{answer}");
}

// Property: the relays that answered per day are those of the question of the census by network, whatever part of the
// registry the rest of the page has, and the page leads to its document. Source of truth: the rows written here.
#[tokio::test]
async fn map_per_day() {
    let db = crate::recorded::world().await;
    let rows = "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) VALUES \
                (20795, 'answered', 'network', 'clearnet', 811, 852, 700, 9), \
                (20795, 'answered', 'network', 'tor', 41, 852, 41, 0), \
                (20796, 'answered', 'network', 'clearnet', 813, 855, 700, 9), \
                (20796, 'answered', 'network', 'tor', 42, 855, 42, 0), \
                (20796, 'known', 'network', 'clearnet', 999, 999, 900, 9)";
    world::ch(&db, rows).await;
    let addr = start(app(&db).await, http::api(), web::with_api(web::pages())).await;
    for target in ["/map", "/map?scope=known"] {
        let answer = asked(addr, target, OPS).await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        let page = tags(answer.text());
        let numbers = said(within(&page, "numbers"));
        for row in ["2026-12-0881141", "2026-12-0981342"] {
            assert!(numbers.contains(row), "{row}: {numbers}");
        }
        assert!(!numbers.contains("999"), "{target}: {numbers}");
        let document = "/v1/stats/relay-census?by=network";
        assert!(page.iter().any(|tag| tag.get("href") == Some(document)));
    }
}
