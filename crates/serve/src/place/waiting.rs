//! The places without real data yet: each opens and says so. A line leaves when its place has a `Served`.
//!
//! Below them stand the addresses of the pages before these whose place has no data yet; they leave with the last place.

use axum::routing::get;
use bigbrotr_pages::page::{Message, Page, Part, Section, text};
use bigbrotr_pages::to::Place;

use crate::http::{Caller, Pages};
use crate::web::Html;

/// The address, the title, and the place of the bar.
const WAITING: [(&str, &str, Place); 23] = [
    ("/", "Overview", Place::Overview),
    ("/events", "Events", Place::Events),
    ("/pubkeys", "Pubkeys", Place::Pubkeys),
    ("/pubkey/{key}", "Pubkey", Place::Pubkeys),
    ("/compare", "Compare relays", Place::Relays),
    ("/groups-of-relays", "Groups of relays", Place::Relays),
    ("/changes", "Changes", Place::Relays),
    ("/kinds", "Kinds", Place::Kinds),
    ("/kind/{kind}", "Kind", Place::Kinds),
    ("/tags", "Tags", Place::Tags),
    ("/tag/{name}", "Tag", Place::Tags),
    ("/tag/{name}/{value}", "Tag", Place::Tags),
    ("/statistics", "Statistics", Place::Statistics),
    ("/statistic/{name}", "Statistic", Place::Statistics),
    ("/search", "Search", Place::Search),
    ("/guide", "Guide", Place::Guide),
    ("/data", "Data", Place::Data),
    ("/go", "Search", Place::Search),
    ("/authors/{key}", "Pubkey", Place::Pubkeys),
    ("/rank", "Ranking", Place::Pubkeys),
    ("/coverage", "Coverage", Place::Statistics),
    ("/docs", "Data", Place::Data),
    ("/docs/problems", "Data", Place::Data),
];

pub(super) fn pages(pages: Pages) -> Pages {
    WAITING.iter().fold(pages, |pages, (path, title, place)| {
        pages.public(path, get(async |_: Caller| Html::of(&page(title, place))))
    })
}

fn page(title: &str, place: &Place) -> Page {
    let message = Part::Message(Message {
        title: "No data".to_owned(),
        text: text("This page does not read the record yet.").into(),
        ways: Vec::new(),
        failed: false,
    });
    Page {
        to: place.clone().into(),
        title: text(title).into(),
        about: Vec::new(),
        as_of: None,
        rows: vec![vec![Section::first(vec![message])]],
        groups: Vec::new(),
    }
}
