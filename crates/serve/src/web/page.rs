//! The frame of every page (`templates/base.html`): the head, the bar, the context line, the footer.

use askama::Template;
use bigbrotr_core::doc::METHODS;

use super::assets;
use super::blocks::{Source, command_of};
use super::chart::Tables;
use super::fmt;
use super::go_on::Next;
use super::head::{Context, Share};
use super::html::Html;
use super::login;

/// Who reads a page. It decides what the bar offers: nothing that the reader cannot open (docs/spec/web.md#access).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reader {
    /// No token in `private` mode: only the login.
    #[default]
    Stranger,
    /// No token in `public` mode.
    Visitor,
    /// A token, in `public` or in `private` mode; `ops`: its scope opens the operator view.
    Token { public: bool, ops: bool },
}

impl Reader {
    pub fn is_ops(self) -> bool {
        matches!(self, Reader::Token { ops: true, .. })
    }

    /// The installation runs in `public` mode.
    pub fn in_public(self) -> bool {
        matches!(self, Reader::Visitor | Reader::Token { public: true, .. })
    }
}

/// A page with one address. Its name stands here alone: the bar, the title, the path over a title and each link take it from
/// here, and a question of the statistics has its own in the core (docs/spec/web.md#pages, "Names").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Relays,
    Compare,
    Map,
    Events,
    Kinds,
    Statistics,
    Coverage,
    Ranking,
    About,
    Status,
    Configuration,
    Login,
    Api,
    Methods,
    Problems,
}

impl Place {
    /// The places of the bar, in their order.
    const BAR: [Place; 9] = [
        Place::Relays,
        Place::Events,
        Place::Kinds,
        Place::Statistics,
        Place::Coverage,
        Place::Ranking,
        Place::About,
        Place::Status,
        Place::Configuration,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Place::Relays => "Relays",
            Place::Compare => "Compare relays",
            Place::Map => "Relays by country and network",
            Place::Events => "Events",
            Place::Kinds => "Kinds",
            Place::Statistics => "Statistics",
            Place::Coverage => "Coverage",
            Place::Ranking => "Ranking",
            Place::About => "About",
            Place::Status => "Status",
            Place::Configuration => "Configuration",
            Place::Login => "Operator login",
            Place::Api => "HTTP API",
            Place::Methods => "How it is counted",
            Place::Problems => "Error types",
        }
    }

    pub const fn path(self) -> &'static str {
        match self {
            Place::Relays => "/relays",
            Place::Compare => "/relays/compare",
            Place::Map => "/map",
            Place::Events => "/events",
            Place::Kinds => "/kinds",
            Place::Statistics => "/stats",
            Place::Coverage => "/coverage",
            Place::Ranking => "/rank",
            Place::About => "/about",
            Place::Status => "/status",
            Place::Configuration => "/config",
            Place::Login => "/login",
            Place::Api => "/docs",
            Place::Methods => METHODS,
            Place::Problems => "/docs/problems",
        }
    }

    /// What the page answers, for a link that says it after the name and a colon; `None`: no link says it.
    pub fn answers(self) -> Option<&'static str> {
        match self {
            Place::Relays => Some("which there are, and what each offers"),
            Place::Map => Some("where they are"),
            Place::Kinds => Some("which are in use"),
            Place::Statistics => Some("one page per question, with its answer now"),
            Place::Coverage => Some("how much of the past was read"),
            Place::Ranking => Some("which keys the seeds trust"),
            Place::About => Some("who runs this installation, and how to read a number"),
            _ => None,
        }
    }

    /// `Kinds: which are in use`.
    pub fn with_answer(self) -> String {
        match self.answers() {
            Some(answers) => format!("{}: {answers}", self.name()),
            None => self.name().to_owned(),
        }
    }

    /// The link to the page, with its name.
    pub fn link(self) -> Html {
        #[derive(Template)]
        #[template(source = r#"<a href="{{ path }}">{{ name }}</a>"#, ext = "html")]
        struct Link {
            path: &'static str,
            name: &'static str,
        }
        Html::of(&Link {
            path: self.path(),
            name: self.name(),
        })
    }
}

/// What a page says of itself to its frame. A template that extends `base.html` has it as its field `page`.
#[derive(Clone, Debug, Default)]
pub struct Page {
    /// The thing first: `Relays`. Never a byte of a stranger but an id (docs/spec/web.md#share).
    pub title: String,
    /// `title` is the whole title: the page of one event or key, the home, the status.
    pub alone: bool,
    /// `None`: a page that another site has no use for, an error or the login.
    pub share: Option<Share>,
    pub context: Context,
    /// The time of the data, `as_of_ms` of the document: 0 before the first acknowledged epoch, `None` on a page that
    /// shows no data.
    pub as_of_ms: Option<i64>,
    /// The place that this page belongs to.
    pub place: Option<Place>,
    /// The page knows that no event is stored, of a relay or of an import, so the bar does not lead to the events.
    pub no_events: bool,
    /// The page loads the one script, which fetches it again (docs/spec/web.md#status).
    pub script: bool,
    /// The page has the universal box in its body, so the bar has none.
    pub own_box: bool,
    /// The values of its charts, as tables.
    pub numbers: Vec<Html>,
    pub tables: Tables,
    /// How the numbers are counted, a sentence each: method, a case left out, a definition.
    pub method: Vec<Html>,
    pub sources: Vec<Source>,
    /// The documents that the page shows, as paths of the API.
    pub json: Vec<String>,
    /// The address of the page with the data of this instant.
    pub instant: Option<String>,
    /// The command that prints the same.
    pub cli: Option<String>,
    /// Of a page of the statistics.
    pub cited: Option<Cited>,
    /// The links at its end.
    pub go_on: Vec<Next>,
}

/// How to cite the numbers of a statistics page and how to keep them (docs/spec/web.md#stats-page).
#[derive(Clone, Debug)]
pub struct Cited {
    /// The number that the page opens with, in full and with its words.
    pub answer: Option<Html>,
    /// The field `cite` of the document that has it, unchanged.
    pub line: String,
    /// The address that gives the same numbers later too; `None` for a table that keeps only its last state.
    pub link: Option<String>,
    /// The recipe that counts them at an earlier day, for such a table.
    pub recipe: Option<Html>,
}

impl Cited {
    /// The address of `link`, and its words.
    pub fn later(&self) -> Option<(&str, String)> {
        let link = self.link.as_deref()?;
        Some((link, fmt::address(link)))
    }

    /// The command that gives the numbers again: the last part of the line.
    pub(super) fn command(&self) -> Option<String> {
        command_of(&self.line).map(str::to_owned)
    }
}

impl Page {
    /// The tables of the charts. A ranked list is its own, and has none here.
    pub fn number_tables(&self) -> Vec<&Html> {
        self.numbers
            .iter()
            .filter(|table| !table.as_str().is_empty())
            .collect()
    }

    pub fn has_open_tables(&self) -> bool {
        self.tables == Tables::Open
    }

    pub fn source_lines(&self) -> Vec<Html> {
        self.sources.iter().cloned().map(Html::from).collect()
    }

    /// The documents that no line of `sources` leads to. A serve has the reference exactly when it has the API.
    pub fn other_json(&self) -> Vec<&String> {
        let is_other = |json: &&String| self.sources.iter().all(|s| s.json.as_ref() != Some(*json));
        let has_api = self.context.leads("/docs");
        self.json
            .iter()
            .filter(|json| has_api && is_other(json))
            .collect()
    }

    pub fn is_cited(&self) -> bool {
        let is_known = self.instant.is_some() || self.cli.is_some() || self.cited.is_some();
        // a file, a statement, or a view that a reader can ask: the name of a table alone leads nowhere
        let is_view = |s: &Source| s.views.iter().any(|name| name.starts_with("bb."));
        let leads =
            |s: &Source| is_view(s) || s.json.is_some() || s.csv.is_some() || s.sql.is_some();
        is_known || self.sources.iter().any(leads) || !self.other_json().is_empty()
    }

    pub fn is_at(&self, place: &Place) -> bool {
        // the map and the comparison are tabs of the list of relays
        let own = match self.place {
            Some(Place::Map | Place::Compare) => Some(Place::Relays),
            own => own,
        };
        own.as_ref() == Some(place)
    }

    /// The words of the tab.
    pub fn full_title(&self) -> String {
        match (self.alone, self.context.reader.in_public()) {
            (true, _) => self.title.clone(),
            (false, true) => format!("{} · {}", self.title, self.context.installation()),
            (false, false) => format!("{} · BigBrotr", self.title),
        }
    }

    /// What another site shows, with the absolute address; `None` in `private` mode, whose pages nobody else opens.
    pub fn shared(&self) -> Option<(String, &str)> {
        let share = self.share.as_ref()?;
        let origin = self.context.origin.as_ref()?;
        let public = self.context.reader.in_public();
        public.then(|| {
            (
                format!("{origin}{}", share.path),
                share.description.as_str(),
            )
        })
    }

    pub fn context_line(&self) -> Html {
        self.context.line(self.as_of_ms)
    }

    /// The places of the bar: what this serve has and this reader can open.
    pub fn places(&self) -> Vec<&'static Place> {
        let open = |place: &&Place| match self.context.reader {
            Reader::Stranger => false,
            Reader::Visitor | Reader::Token { ops: false, .. } => {
                !matches!(place, Place::Status | Place::Configuration)
            }
            Reader::Token { ops: true, .. } => true,
        };
        let there = |place: &&Place| self.context.leads(place.path());
        let bar: &'static [Place] = &Place::BAR;
        bar.iter().filter(open).filter(there).collect()
    }

    /// Why a place of the bar has nothing to show yet (docs/spec/web.md#status); its page still answers.
    pub fn closed(&self, place: &Place) -> Option<&'static str> {
        (self.no_events && !self.is_at(place) && *place == Place::Events)
            .then_some("no event is stored yet")
    }

    /// The way to the reference of the API, in the footer.
    pub fn reference(&self) -> Option<Html> {
        let is_there = self.context.leads(Place::Api.path());
        is_there.then(|| Place::Api.link())
    }

    /// The way to the login, for a reader with no session.
    pub fn login(&self) -> Option<Html> {
        let is_out = matches!(self.context.reader, Reader::Stranger | Reader::Visitor);
        (is_out && self.context.leads(login::PATH)).then(|| Place::Login.link())
    }

    pub fn mode(&self) -> &'static str {
        if self.context.reader.in_public() {
            "public"
        } else {
            "private"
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
