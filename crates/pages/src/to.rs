//! The places. Each has one word, and from it come the address of its page, the route of its data and its command:
//! `/event/ID`, `/v1/event/ID`, `event ID`. A link is a `To`, never a string, so a place that goes stops the build.

use bigbrotr_core::shell_word;
use bigbrotr_core::url::{escape, relay_path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Overview,
    Events,
    /// By its id, hex.
    Event(String),
    /// The relays of an event, each with its state.
    Copies(String),
    Pubkeys,
    /// By its key, hex.
    Pubkey(String),
    Relays,
    /// By its URL.
    Relay(String),
    Compare,
    Groups,
    Changes,
    Kinds,
    Kind(u16),
    Tags,
    Tag(String),
    TagValue(String, String),
    Statistics,
    Statistic(&'static str),
    Installation,
    Search,
    Guide,
    Data,
    /// The description of the API for programs (OpenAPI), only as data.
    Api,
    Login,
    /// The page that holds the link.
    Here,
}

/// The places of the bar, in their order.
pub const BAR: [(Place, &str); 8] = [
    (Place::Overview, "Overview"),
    (Place::Events, "Events"),
    (Place::Pubkeys, "Pubkeys"),
    (Place::Relays, "Relays"),
    (Place::Kinds, "Kinds"),
    (Place::Tags, "Tags"),
    (Place::Statistics, "Statistics"),
    (Place::Installation, "Installation"),
];

impl Place {
    /// Its word, and what names one of its things.
    fn words(&self) -> (&'static str, Vec<String>) {
        match self {
            Place::Overview => ("overview", vec![]),
            Place::Events => ("events", vec![]),
            Place::Event(id) | Place::Copies(id) => ("event", vec![id.clone()]),
            Place::Pubkeys => ("pubkeys", vec![]),
            Place::Pubkey(key) => ("pubkey", vec![key.clone()]),
            Place::Relays => ("relays", vec![]),
            Place::Relay(url) => ("relay", vec![url.clone()]),
            Place::Compare => ("compare", vec![]),
            Place::Groups => ("groups-of-relays", vec![]),
            Place::Changes => ("changes", vec![]),
            Place::Kinds => ("kinds", vec![]),
            Place::Kind(kind) => ("kind", vec![kind.to_string()]),
            Place::Tags => ("tags", vec![]),
            Place::Tag(name) => ("tag", vec![name.clone()]),
            Place::TagValue(name, value) => ("tag", vec![name.clone(), value.clone()]),
            Place::Statistics => ("statistics", vec![]),
            Place::Statistic(name) => ("statistic", vec![(*name).to_owned()]),
            Place::Installation => ("installation", vec![]),
            Place::Search => ("search", vec![]),
            Place::Guide => ("guide", vec![]),
            Place::Data => ("data", vec![]),
            Place::Api => ("openapi.json", vec![]),
            Place::Login => ("login", vec![]),
            Place::Here => ("", vec![]),
        }
    }

    /// The place of the bar under which this one stands.
    pub fn bar(&self) -> Option<Place> {
        Some(match self {
            Place::Event(_) | Place::Copies(_) => Place::Events,
            Place::Pubkey(_) => Place::Pubkeys,
            Place::Relay(_) | Place::Compare | Place::Groups | Place::Changes => Place::Relays,
            Place::Kind(_) => Place::Kinds,
            Place::Tag(_) | Place::TagValue(..) => Place::Tags,
            Place::Statistic(_) => Place::Statistics,
            place => BAR.iter().find(|(bar, _)| bar == place)?.0.clone(),
        })
    }
}

/// A place, what a reader chose there, and a section of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct To {
    pub place: Place,
    /// `?after=50` in an address, `--after 50` in a command.
    pub choices: Vec<(&'static str, String)>,
    pub section: &'static str,
    /// The data of the place, not its page.
    pub data: bool,
}

impl From<Place> for To {
    fn from(place: Place) -> To {
        To {
            place,
            choices: Vec::new(),
            section: "",
            data: false,
        }
    }
}

impl To {
    /// A section of the page that holds the link.
    pub fn section(id: &'static str) -> To {
        To {
            section: id,
            ..To::from(Place::Here)
        }
    }

    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> To {
        self.choices.push((name, value.into()));
        self
    }

    pub fn data(self) -> To {
        To { data: true, ..self }
    }

    /// `/kind/1?after=50#relays`, `/v1/kind/1?after=50`
    pub fn address(&self) -> String {
        let (word, names) = self.place.words();
        let mut out = match &self.place {
            Place::Here => String::new(),
            Place::Overview if !self.data => "/".to_owned(),
            Place::Relay(url) => format!("/{word}/{}", relay_path(url)),
            _ => [word]
                .into_iter()
                .chain(names.iter().map(String::as_str))
                .fold(String::new(), |out, name| out + "/" + &escape(name)),
        };
        if self.data {
            out.insert_str(0, "/v1");
        }
        if matches!(self.place, Place::Copies(_)) {
            out.push_str("/relays");
        }
        for (i, (name, value)) in self.choices.iter().enumerate() {
            out.push(if i == 0 { '?' } else { '&' });
            out.push_str(&format!("{name}={}", escape(value)));
        }
        if !self.section.is_empty() {
            out.push_str(&format!("#{}", self.section));
        }
        out
    }

    /// `event 751a… --after 50`, what stands behind `bigbrotr`; `None` for a place without data.
    pub fn command(&self) -> Option<String> {
        if matches!(
            self.place,
            Place::Guide | Place::Data | Place::Api | Place::Login | Place::Here
        ) {
            return None;
        }
        let (word, names) = self.place.words();
        let mut out = word.to_owned();
        for name in &names {
            out.push_str(&format!(" {}", shell_word(name)));
        }
        if matches!(self.place, Place::Copies(_)) {
            out.push_str(" --relays");
        }
        for (name, value) in &self.choices {
            out.push_str(&format!(" --{name} {}", shell_word(value)));
        }
        Some(out)
    }
}
