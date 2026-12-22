//! The frame of every page (`templates/base.html`): the head, the bar, the footer.

use super::assets;
use super::html::Html;

/// Who reads a page. It decides what the bar offers: nothing that the reader cannot open (docs/spec/web.md#access).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reader {
    /// No token in `private` mode: only the login. Until the access rules have named a reader, everyone.
    #[default]
    Stranger,
    /// No token in `public` mode.
    Visitor,
    /// A token, in `public` or in `private` mode; `ops`: its scope opens the operator view.
    Token { public: bool, ops: bool },
}

/// A place of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Relays,
    Events,
    Statistics,
    Coverage,
    About,
    Status,
    Config,
}

impl Place {
    pub fn name(self) -> &'static str {
        match self {
            Place::Relays => "Relays",
            Place::Events => "Events",
            Place::Statistics => "Statistics",
            Place::Coverage => "Coverage",
            Place::About => "About",
            Place::Status => "Status",
            Place::Config => "Config",
        }
    }

    pub fn path(self) -> &'static str {
        match self {
            Place::Relays => "/relays",
            Place::Events => "/events",
            Place::Statistics => "/stats",
            Place::Coverage => "/coverage",
            Place::About => "/about",
            Place::Status => "/status",
            Place::Config => "/config",
        }
    }
}

/// What a page says of itself to its frame. A template that extends `base.html` has it as its field `page`.
#[derive(Clone, Debug, Default)]
pub struct Page {
    /// The thing first: `Relays`. Never a byte of a stranger but an id (docs/spec/web.md#share).
    pub title: String,
    pub reader: Reader,
    /// The place that this page belongs to.
    pub place: Option<Place>,
    /// The page has the universal box in its body, so the bar has none.
    pub own_box: bool,
    /// The documents that the page shows, as paths of the API.
    pub json: Vec<String>,
    /// The command that prints the same.
    pub cli: Option<String>,
}

impl Page {
    pub fn is_at(&self, place: &Place) -> bool {
        self.place.as_ref() == Some(place)
    }

    /// The places of the bar that this reader can open.
    pub fn places(&self) -> &'static [Place] {
        const ALL: &[Place] = &[
            Place::Relays,
            Place::Events,
            Place::Statistics,
            Place::Coverage,
            Place::About,
            Place::Status,
            Place::Config,
        ];
        match self.reader {
            Reader::Stranger => &[],
            Reader::Visitor | Reader::Token { ops: false, .. } => ALL.get(..5).unwrap_or_default(),
            Reader::Token { ops: true, .. } => ALL,
        }
    }

    /// Whether the footer leads to the login.
    pub fn login(&self) -> bool {
        matches!(self.reader, Reader::Stranger | Reader::Visitor)
    }

    pub fn mode(&self) -> &'static str {
        match self.reader {
            Reader::Stranger | Reader::Token { public: false, .. } => "private",
            Reader::Visitor | Reader::Token { public: true, .. } => "public",
        }
    }

    pub fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    /// The folder of the stylesheet, the fonts and the icon.
    pub fn files(&self) -> &'static str {
        assets::BASE.as_str()
    }

    pub fn signs(&self) -> &'static Html {
        &assets::SIGNS
    }
}
