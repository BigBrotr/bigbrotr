//! The two or three pages that a reader goes on to from a page (docs/spec/web.md#go-on). Each link has the words of what it
//! leads to.

use super::address::Address;
use super::head::Context;
use super::page::{Page, Place};

/// A link at the end of a page.
#[derive(Clone, Debug)]
pub struct Next {
    pub href: String,
    pub words: String,
}

/// What a page leads to.
pub(super) enum Go {
    Place(Place),
    /// The page of one thing: its route, its address, and its words.
    Thing(&'static str, String, &'static str),
}

impl Go {
    /// The link, where this serve has the page and the reader can open it.
    pub(super) fn of(&self, context: &Context) -> Option<Next> {
        let (route, href, words) = match self {
            Go::Place(place) => {
                let path = place.path().to_owned();
                (path.clone(), path, place.with_answer())
            }
            Go::Thing(route, href, words) => {
                ((*route).to_owned(), href.clone(), (*words).to_owned())
            }
        };
        context.leads(&route).then_some(Next { href, words })
    }
}

/// `path` with one parameter.
pub(super) fn with(path: &str, name: &str, value: &str) -> String {
    Address(vec![(name.to_owned(), value.to_owned())]).to(path, &[], &[])
}

impl Place {
    /// What a reader of the page asks next. The operator's pages and the reference have links of their own.
    pub(super) fn go_on(self) -> &'static [Go] {
        match self {
            Place::Relays | Place::Events | Place::About => &[Go::Place(Place::Coverage)],
            Place::Coverage => &[Go::Place(Place::About)],
            Place::Ranking
            | Place::Status
            | Place::Configuration
            | Place::Login
            | Place::Api
            | Place::Problems => &[],
        }
    }
}

impl Page {
    /// The page with the way to `pages` at its end.
    pub(super) fn going_on(mut self, pages: &[Go]) -> Page {
        self.go_on = pages.iter().filter_map(|go| go.of(&self.context)).collect();
        self
    }
}
