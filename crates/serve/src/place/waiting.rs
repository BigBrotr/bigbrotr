//! The places without real data yet: each opens and says so. A line leaves when its place has a `Served`.
//!
//! `/docs/problems` is the address that the `type` of each problem names.

use axum::routing::get;
use bigbrotr_pages::page::{AsOf, Message, Page, Part, Section, text};
use bigbrotr_pages::to::Place;

use crate::http::{Caller, Pages};
use crate::web::{Context, Html};

/// The address, the title, and the place of the bar.
const WAITING: [(&str, &str, Place); 2] = [
    ("/events", "Events", Place::Events),
    ("/docs/problems", "Data", Place::Data),
];

pub(super) fn pages(pages: Pages) -> Pages {
    WAITING.iter().fold(pages, |pages, (path, title, place)| {
        pages.public(
            path,
            get(async |_: Caller, context: Context| Html::of(&page(title, place), context.reader)),
        )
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
        as_of: AsOf::Now,
        rows: vec![vec![Section::first(vec![message])]],
        groups: Vec::new(),
    }
}
