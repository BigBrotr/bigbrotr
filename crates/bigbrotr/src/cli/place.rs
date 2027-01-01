//! The options of the commands of the places: the words of their addresses.

use bigbrotr_core::time::Time;
use clap::ValueEnum;

use super::args::clock_since;

/// `event REF`.
#[derive(clap::Args, Debug)]
pub(crate) struct EventArgs {
    /// hex, note1…, nevent1…, naddr1… or kind:pubkey:d
    // Text, not a parsed value: clap repeats a refused value in its error, and the input can be an nsec1… key.
    #[arg(value_name = "REF")]
    pub(crate) reference: String,
    /// What was known then: Unix seconds, a day, a month, a UTC time or a span (24h, 30d); default: now
    #[arg(long, value_name = "T", value_parser = clock_since)]
    pub(crate) at: Option<Time>,
    /// Print the signed event as one JSON line
    #[arg(long)]
    pub(crate) signed: bool,
    /// Every relay with its state, also those that never had it
    #[arg(long, conflicts_with = "signed")]
    pub(crate) all_relays: bool,
    /// Only the relays that have it or had it
    #[arg(long, group = "section")]
    pub(crate) relays: bool,
    /// Only its thread
    #[arg(long, group = "section")]
    pub(crate) thread: bool,
    /// Only what cites it
    #[arg(long, group = "section")]
    pub(crate) cited_by: bool,
    /// Only the pubkeys that it follows (kind 3)
    #[arg(long, group = "section")]
    pub(crate) follows: bool,
    /// Only its versions
    #[arg(long, group = "section")]
    pub(crate) versions: bool,
    /// Only its tags
    #[arg(long, group = "section")]
    pub(crate) tags: bool,
    /// The rows of each list, 1 to 500
    #[arg(long, value_name = "N", default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..=500))]
    pub(crate) limit: u16,
    /// The next of a list: the rows behind the ones of that answer
    #[arg(long, value_name = "NEXT")]
    pub(crate) after: Option<String>,
    /// Print every line, to 500 rows of each list
    #[arg(long)]
    pub(crate) all: bool,
}

impl EventArgs {
    /// The one section that is asked for, by its id on the page.
    pub(crate) fn section(&self) -> Option<&'static str> {
        let sections = [
            (self.relays, "relays"),
            (self.thread, "thread"),
            (self.cited_by, "cited-by"),
            (self.follows, "follows"),
            (self.versions, "versions"),
            (self.tags, "tags"),
        ];
        sections.into_iter().find(|(is, _)| *is).map(|(_, id)| id)
    }
}

/// `events`: the filter and the order of `/v1/events`.
#[derive(clap::Args, Debug)]
pub(crate) struct EventsArgs {
    /// A whole NIP-01 filter: one JSON object, in quotes, in place of the options of a filter
    #[arg(value_name = "FILTER", conflicts_with_all = ["id", "author", "kind", "tag", "since", "until", "search"])]
    pub(crate) filter: Option<String>,
    /// Ids: hex, note1… or nevent1…, comma-separated
    #[arg(long, value_delimiter = ',')]
    id: Vec<String>,
    /// Pubkeys: hex, npub1… or nprofile1…, comma-separated
    #[arg(long, value_delimiter = ',')]
    author: Vec<String>,
    /// Kinds, comma-separated
    #[arg(long, value_delimiter = ',')]
    kind: Vec<String>,
    /// A tag of one letter, as t=ferry; given again, one more
    #[arg(long, value_name = "T=VALUE")]
    tag: Vec<String>,
    /// Written since: Unix seconds, a day, a month, a UTC time or a span (24h, 30d)
    #[arg(long, value_name = "T")]
    since: Option<String>,
    /// Written until, itself included
    #[arg(long, value_name = "T")]
    until: Option<String>,
    /// Words of the text; "two words" in double quotes is a phrase
    #[arg(long, value_name = "WORDS")]
    search: Option<String>,
    /// Only the events that this relay had
    #[arg(long, value_name = "URL")]
    relay: Option<String>,
    /// newest: by the time that the author wrote (the default); arrival: as they came here
    #[arg(long, value_enum)]
    order: Option<EventsOrder>,
    /// With --order arrival: came here since
    #[arg(long, value_name = "T")]
    arrived_since: Option<String>,
    /// With --order arrival: came here until, itself included
    #[arg(long, value_name = "T")]
    arrived_until: Option<String>,
    /// Count them by day, month or kind, in place of the list
    #[arg(long, value_enum, conflicts_with_all = ["order", "after", "all", "follow"])]
    by: Option<EventsBy>,
    /// The relays of each event too (with --json)
    #[arg(long)]
    with_relays: bool,
    /// Go on with the events that come from now on
    #[arg(long, conflicts_with_all = ["order", "after", "all", "limit", "search", "arrived_since", "arrived_until"])]
    pub(crate) follow: bool,
    /// The rows of one page, 1 to 500 (default 20)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=500))]
    pub(crate) limit: Option<u16>,
    /// The next of a page: the rows behind it
    #[arg(long, value_name = "NEXT")]
    pub(crate) after: Option<String>,
    /// Every page, one after the other
    #[arg(long)]
    pub(crate) all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum EventsOrder {
    Newest,
    Arrival,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum EventsBy {
    Day,
    Month,
    Kind,
}

impl EventsArgs {
    pub(crate) fn is_by_arrival(&self) -> bool {
        self.follow || self.order == Some(EventsOrder::Arrival)
    }

    /// The same question in the words of an address.
    pub(crate) fn asked(&self) -> Vec<(&'static str, String)> {
        let many = [
            ("id", &self.id),
            ("author", &self.author),
            ("kind", &self.kind),
        ];
        let many = many.into_iter().filter(|(_, values)| !values.is_empty());
        let many = many.map(|(name, values)| (name, values.join(",")));
        let tags = self.tag.iter().map(|tag| ("tag", tag.clone()));
        let one = [
            ("since", &self.since),
            ("until", &self.until),
            ("search", &self.search),
            ("relay", &self.relay),
            ("arrived_since", &self.arrived_since),
            ("arrived_until", &self.arrived_until),
        ];
        let one = one
            .into_iter()
            .filter_map(|(name, value)| Some((name, value.clone()?)));
        let by = self.by.map(|by| match by {
            EventsBy::Day => "day",
            EventsBy::Month => "month",
            EventsBy::Kind => "kind",
        });
        let words = [
            ("order", self.is_by_arrival().then_some("arrival")),
            ("by", by),
            ("with", self.with_relays.then_some("relays")),
        ];
        let words = words
            .into_iter()
            .filter_map(|(name, word)| Some((name, word?.to_owned())));
        many.chain(tags).chain(one).chain(words).collect()
    }
}
