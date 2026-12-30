//! The arguments of the read commands of v0.4: `author`, `coverage`, `query` and `stats`
//! (docs/spec/cli.md#author-coverage-query, #stats). A flag that a question does not take is no flag of its variant,
//! so clap refuses it.

use bigbrotr_core::doc::{
    self, CensusFact, CensusScope, Common, CountBy as Counted, GroupBy, Headline, Question,
};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::DayOrMonth;
use bigbrotr_query::stats::MAX_REACH_DAYS;
use bigbrotr_store::ops::page::Page;
use clap::builder::{NonEmptyStringValueParser, PossibleValuesParser, TypedValueParser};
use clap::{Subcommand, ValueEnum};

use super::Failure;
use super::args::{Network, State, parse_month};
use crate::date::Date;

/// `author <hex|npub|nprofile>`.
#[derive(clap::Args, Debug)]
pub(crate) struct AuthorArgs {
    /// hex, npub1… or nprofile1…
    // Text, not a parsed value, as the reference of `event`: the input can be an nsec1… key.
    pub(crate) author: String,
}

/// `rank [<pubkey>]`, or `rank --from <key>` (docs/spec/cli.md#rank).
#[derive(clap::Args, Debug)]
#[command(mut_arg("limit", |limit| limit
    .value_parser(clap::value_parser!(u16).range(1..=1000))
    .help("Rows of one page, 1 to 500, or to 1000 with --from (default 100)")))]
pub(crate) struct RankArgs {
    /// One key with the run: hex, npub1… or nprofile1…
    #[arg(value_name = "PUBKEY")]
    pub(crate) pubkey: Option<String>,
    /// Estimate the ranking from this key: 1,000,000 walks over the follows of the run
    #[arg(long, value_name = "KEY", conflicts_with_all = ["pubkey", "min_rank", "cursor", "all"])]
    pub(crate) from: Option<String>,
    /// Only the keys with this rank or more, 0 to 100
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=100))]
    pub(crate) min_rank: Option<u8>,
    /// Refused: a ranking keeps its last state only
    #[arg(long, value_name = "DAY", value_parser = parse_insert_day, hide = true)]
    pub(crate) as_of: Option<Date>,
    #[command(flatten)]
    pub(crate) page: Page,
}

/// `coverage`: the filters of `GET /v1/coverage` (docs/spec/api.md#res-coverage).
#[derive(clap::Args, Debug)]
pub(crate) struct CoverageArgs {
    /// One row per relay, or one row per month
    #[arg(long, value_enum, default_value_t = By::Relay)]
    pub(crate) by: By,
    /// One relay
    #[arg(long, value_name = "URL")]
    pub(crate) relay: Option<String>,
    /// Networks, comma-separated
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) network: Vec<Network>,
    /// State words, comma-separated
    #[arg(long, value_enum, value_delimiter = ',')]
    pub(crate) state: Vec<State>,
    /// How the windows were read
    #[arg(long, value_enum)]
    pub(crate) method: Option<Method>,
    /// Status of a window
    #[arg(long, value_parser = status())]
    pub(crate) status: Option<Status>,
    #[command(flatten)]
    pub(crate) range: Range,
    #[command(flatten)]
    pub(crate) page: Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum By {
    Relay,
    Month,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Method {
    Req,
    Neg,
}

impl From<Method> for bigbrotr_core::Method {
    fn from(method: Method) -> bigbrotr_core::Method {
        match method {
            Method::Req => bigbrotr_core::Method::Req,
            Method::Neg => bigbrotr_core::Method::Neg,
        }
    }
}

/// The words of `core::session::Status`.
fn status() -> impl TypedValueParser<Value = Status> {
    PossibleValuesParser::new(Status::ALL.map(Status::as_str)).try_map(|word| {
        Status::ALL
            .into_iter()
            .find(|s| s.as_str() == word)
            .ok_or("no status of a session")
    })
}

/// `--since`, `--until` and `--month` on `created_at`: days or months only, both ends included
/// (docs/spec/api.md#time-values).
#[derive(clap::Args, Debug)]
pub(crate) struct Range {
    /// The first created_at: a day YYYY-MM-DD or a month YYYY-MM (UTC)
    #[arg(long, value_name = "D", value_parser = DayOrMonth::parse)]
    pub(crate) since: Option<DayOrMonth>,
    /// The last created_at: a day or a month, to its end
    #[arg(long, value_name = "D", value_parser = DayOrMonth::parse)]
    pub(crate) until: Option<DayOrMonth>,
    /// One month YYYY-MM, in place of --since and --until
    #[arg(long, value_name = "M", value_parser = parse_month, conflicts_with_all = ["since", "until"])]
    pub(crate) month: Option<Date>,
}

/// The periods of a statistic (docs/spec/api.md#res-stats, "Which periods an answer holds").
#[derive(clap::Args, Debug)]
pub(crate) struct Periods {
    /// The first created_at: a day YYYY-MM-DD, a month YYYY-MM (UTC), or all; without it the last 30 days, or the last 12 months by week or month
    #[arg(long, value_name = "D", value_parser = First::parse)]
    since: Option<First>,
    /// The last created_at: a day or a month, to its end
    #[arg(long, value_name = "D", value_parser = DayOrMonth::parse)]
    until: Option<DayOrMonth>,
    /// One month YYYY-MM, in place of --since and --until
    #[arg(long, value_name = "M", value_parser = parse_month, conflicts_with_all = ["since", "until"])]
    month: Option<Date>,
}

/// The `--since` of a statistic.
#[derive(Clone, Copy, Debug)]
pub(crate) enum First {
    All,
    At(DayOrMonth),
}

impl First {
    fn parse(text: &str) -> Result<First, String> {
        if text == "all" {
            return Ok(First::All);
        }
        let at = DayOrMonth::parse(text);
        at.map(First::At).map_err(|e| format!("{e}, or all"))
    }
}

impl Periods {
    pub(crate) fn ends(&self) -> (Option<First>, Option<DayOrMonth>) {
        let month = self.month.map(DayOrMonth::Month);
        (month.map(First::At).or(self.since), month.or(self.until))
    }
}

/// `query '<NIP-01 filter>'` or its fields as flags: one walk of the event list, or its count
/// (docs/spec/api.md#pagination, #counts).
#[derive(clap::Args, Debug)]
pub(crate) struct QueryArgs {
    /// A NIP-01 filter: one JSON object, in quotes; or its fields as flags, never both
    #[arg(
        value_parser = NonEmptyStringValueParser::new(),
        required_unless_present = "fields",
        conflicts_with = "fields"
    )]
    pub(crate) filter: Option<String>,
    #[command(flatten)]
    pub(crate) fields: Fields,
    /// created_at: newest first (the default); arrived_ms: as the events arrived here, to follow new data
    #[arg(long, value_enum)]
    pub(crate) sort: Option<EventSort>,
    #[command(flatten)]
    pub(crate) page: Page,
    /// Print how many events of the filter are stored now, in place of them; `stats events` has the closed days
    #[arg(long, conflicts_with_all = ["sort", "arrived_since", "arrived_until", "cursor", "all"])]
    pub(crate) count: bool,
    /// With --count, also print how to cite the number
    #[arg(long, requires = "count")]
    pub(crate) cite: bool,
    /// With --count, the count of each UTC day, UTC month or kind too
    #[arg(long, value_enum, requires = "count")]
    pub(crate) by: Option<Groups>,
    /// Give each event its relays too, 100 events a page at most
    #[arg(long, value_name = "relays", conflicts_with = "count")]
    pub(crate) with: Option<String>,
}

/// The groups of `--count`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Groups {
    Day,
    Month,
    Kind,
}

impl From<Groups> for GroupBy {
    fn from(by: Groups) -> GroupBy {
        match by {
            Groups::Day => GroupBy::Day,
            Groups::Month => GroupBy::Month,
            Groups::Kind => GroupBy::Kind,
        }
    }
}

/// The fields of a filter as flags, each the parameter of the same name of `GET /v1/events`
/// (docs/spec/api.md#query-encoding). Text, not parsed values: the filter has one parser, that of the query core.
#[derive(clap::Args, Debug)]
#[group(id = "fields", multiple = true)]
pub(crate) struct Fields {
    /// Event ids, comma-separated: hex, note1… or nevent1…
    #[arg(long, value_name = "ID")]
    ids: Vec<String>,
    /// The current version of an address: naddr1… or kind:pubkey:d; repeat it for more
    #[arg(long, value_name = "ADDR")]
    coordinates: Vec<String>,
    /// Author keys, comma-separated: hex, npub1… or nprofile1…
    #[arg(long, value_name = "KEY")]
    authors: Vec<String>,
    /// Kinds, comma-separated
    #[arg(long, value_name = "K")]
    kinds: Vec<String>,
    /// A value of a single-letter tag, as t=nostr; repeat it for more
    #[arg(long, value_name = "LETTER=VALUE", value_parser = tag)]
    tag: Vec<(String, String)>,
    /// The first created_at: Unix seconds, a day, a month, a UTC time, a span (24h, 30d) or now
    #[arg(long, value_name = "T")]
    since: Option<String>,
    /// The last created_at, included: the same forms. With none the list ends 15 minutes after now
    #[arg(long, value_name = "T")]
    until: Option<String>,
    /// One month YYYY-MM, in place of --since and --until
    #[arg(long, value_name = "M", conflicts_with_all = ["since", "until"])]
    month: Option<String>,
    /// Only the events seen on this relay
    #[arg(long, value_name = "URL")]
    relay: Option<String>,
    /// With --sort arrived_ms, the first arrival: the forms of --since; now is the end of the data
    #[arg(long, value_name = "T")]
    arrived_since: Option<String>,
    /// With --sort arrived_ms, the last arrival, included: the forms of --since
    #[arg(long, value_name = "T")]
    arrived_until: Option<String>,
}

impl Fields {
    /// The parameters of the `GET` that asks the same.
    pub(crate) fn parameters(&self) -> Vec<(String, String)> {
        let lists = [
            ("ids", &self.ids),
            ("coordinates", &self.coordinates),
            ("authors", &self.authors),
            ("kinds", &self.kinds),
        ];
        let single = [
            ("since", &self.since),
            ("until", &self.until),
            ("month", &self.month),
            ("relay", &self.relay),
            ("arrived_since", &self.arrived_since),
            ("arrived_until", &self.arrived_until),
        ];
        let lists = lists
            .into_iter()
            .flat_map(|(name, values)| values.iter().map(move |v| (name, v)));
        let single = single
            .into_iter()
            .filter_map(|(name, value)| Some((name, value.as_ref()?)));
        lists
            .chain(single)
            .map(|(name, value)| (name.to_owned(), value.clone()))
            .chain(self.tag.iter().cloned())
            .collect()
    }
}

/// `--tag <letter>=<value>`: the parameter `#<letter>` and its value, which can be empty and can hold a `=`.
fn tag(text: &str) -> Result<(String, String), String> {
    text.split_once('=')
        .map(|(letter, value)| (format!("#{letter}"), value.to_owned()))
        .ok_or_else(|| "write a letter, =, and the value: t=nostr".to_owned())
}

/// The value names the field that orders the walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub(crate) enum EventSort {
    CreatedAt,
    ArrivedMs,
}

impl From<EventSort> for bigbrotr_query::EventSort {
    fn from(sort: EventSort) -> bigbrotr_query::EventSort {
        match sort {
            EventSort::CreatedAt => bigbrotr_query::EventSort::CreatedAt,
            EventSort::ArrivedMs => bigbrotr_query::EventSort::ArrivedMs,
        }
    }
}

/// `stats [<question>]`: with none the list of the questions.
#[derive(clap::Args, Debug)]
pub(crate) struct StatsArgs {
    #[command(subcommand)]
    pub(crate) question: Option<StatsCmd>,
    /// Also print how to cite the answer
    #[arg(long, global = true)]
    pub(crate) cite: bool,
}

/// `stats <question>`.
#[derive(Subcommand, Debug)]
pub(crate) enum StatsCmd {
    /// How many events, per closed day or month, by kind, NIP or family; `query --count` counts any filter now
    Events {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        kinds: Kinds,
        #[command(flatten)]
        groups: KindGroups,
        /// The period of a row
        #[arg(long, value_enum)]
        period: Option<EventsPeriod>,
        #[command(flatten)]
        against: Against,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// On how many relays the events of a month were seen
    Replication {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        kinds: Kinds,
        /// What is counted per event: the relays seen holding it at any time, those that held it at their last audit, or
        /// the distinct content groups
        #[arg(long, value_enum, default_value_t = CountBy::SeenAtAnyTime)]
        count_by: CountBy,
        #[command(flatten)]
        order: Order,
        #[command(flatten)]
        against: Against,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// Active authors per day, week and month, the one-time keys apart
    Authors {
        #[command(flatten)]
        asked: Asked,
        /// The period of a row
        #[arg(long, value_enum)]
        period: Option<Period>,
        #[command(flatten)]
        against: Against,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// How many authors signed an event of a kind, a NIP or a family in a month, and the share of the most active
    AuthorVolume {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        kinds: Kinds,
        #[command(flatten)]
        groups: KindGroups,
        #[command(flatten)]
        against: Against,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// The events that the most different authors referred to on a day
    Cited {
        /// The insert day of the references, YYYY-MM-DD: the last closed one if none is given
        #[arg(long, visible_alias = "day", value_name = "DAY", value_parser = parse_insert_day)]
        as_of: Option<Date>,
        /// Count and order by this kind of reference
        #[arg(long, value_enum, default_value_t = Reference::Any)]
        reference: Reference,
        /// Only the events of this record, not those of which only the references are here
        #[arg(long, value_enum)]
        only: Option<Only>,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// How long after its created_at an event first arrives
    Delay {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        kinds: Kinds,
        #[command(flatten)]
        order: Order,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// Deletion and vanish requests, and the stored events that they mark
    Deletions {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        against: Against,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// Which relays hold the same events
    Overlap {
        #[command(flatten)]
        asked: Asked,
        /// The pairs of one relay
        #[arg(long, value_name = "URL")]
        relay: Option<String>,
        /// One pair, with --relay-b
        #[arg(long, value_name = "URL", requires = "relay_b")]
        relay_a: Option<String>,
        /// One pair, with --relay-a
        #[arg(long, value_name = "URL", requires = "relay_a")]
        relay_b: Option<String>,
        /// The containment, both ways, that joins two relays in one content group: 0 to 1 (default 0.99)
        #[arg(long, value_name = "SHARE", value_parser = parse_share)]
        group_containment: Option<f64>,
        /// The least number of shared events that joins them (default 10000)
        #[arg(long, value_name = "N")]
        group_min_shared: Option<u64>,
        /// The pairs between so many relays alone, those with the most events of the month: 2 to 1000
        #[arg(long, value_name = "N", conflicts_with_all = ["relay", "relay_a", "relay_b"])]
        largest: Option<u16>,
        #[command(flatten)]
        order: Order,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// The headline numbers over time: each period as shown first and last, and what changed
    Summary {
        #[command(flatten)]
        asked: Asked,
        /// Headlines, comma-separated (default: all)
        #[arg(long, value_name = "NAME", value_delimiter = ',', value_parser = headline())]
        name: Vec<Headline>,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// The statistics of one relay
    Relay {
        /// The relay URL
        url: String,
        #[command(flatten)]
        asked: Asked,
    },
    /// How far apart the first and the last relay gave one event, by the number of its relays
    ArrivalSpread {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        kinds: Kinds,
        #[command(flatten)]
        order: Order,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// What each relay did when it was asked for one event by its id
    #[command(mut_arg("since", |arg| arg.help("The first day YYYY-MM-DD or month YYYY-MM (UTC) in which the relays were asked, or all; without it the last 12 months")),
              mut_arg("until", |arg| arg.help("The last day or month in which they were asked, to its end")),
              mut_arg("month", |arg| arg.help("One month YYYY-MM, in place of --since and --until")))]
    SpotChecks {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        relay: OfRelay,
        /// A share of fewer answers is not printed (default 20)
        #[arg(long, value_name = "N")]
        min_answers: Option<u64>,
        /// The order: a largest share first, or by relay (default not_served_share)
        #[arg(long, value_enum)]
        sort: Option<SpotCheckSort>,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// What the relays that received a deletion request did with the events that it names
    DeletionCompliance {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        relay: OfRelay,
        #[command(flatten)]
        kinds: Kinds,
        #[command(flatten)]
        order: Order,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// The events that none of the relays that had them still has, as far as their audits say
    NoHolderLeft {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        kinds: Kinds,
        #[command(flatten)]
        order: Order,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// The events that a relay was expected to have and does not, and the authors that stand out
    SelectiveAbsence {
        #[command(flatten)]
        asked: Asked,
        #[command(flatten)]
        relay: OfRelay,
        #[command(flatten)]
        kinds: Kinds,
        /// An author stands out from this missing share on: 0 to 1 (default 0.9)
        #[arg(long, value_name = "SHARE", value_parser = parse_share)]
        author_share: Option<f64>,
        /// It stands out only where the missing share of the relay and kind is below this one: 0 to 1 (default 0.1)
        #[arg(long, value_name = "SHARE", value_parser = parse_share)]
        relay_share: Option<f64>,
        #[command(flatten)]
        order: Order,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// How much of the time each relay could be reached from this installation, and how fast it answered
    RelayReach {
        #[command(flatten)]
        as_of: AsOf,
        #[command(flatten)]
        relay: OfRelay,
        /// The window: this many ended days, 1 to 366 (default 30)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=i64::from(MAX_REACH_DAYS)))]
        days: Option<u16>,
        /// The share of a relay with fewer checks is not printed (default 5)
        #[arg(long, value_name = "N")]
        min_checks: Option<u64>,
        /// The relays of one network
        #[arg(long, value_enum)]
        network: Option<Network>,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// How many relays each ended day had, together or by one fact, such as the software that they state
    RelayCensus {
        #[command(flatten)]
        asked: Asked,
        /// One row for each value of this fact (default all: one row a day)
        #[arg(long, value_name = "FACT", value_parser = word_of(CensusFact::EVERY, CensusFact::as_str))]
        by: Option<CensusFact>,
        /// The relays that answered a check on the day, or every one known at its end (default answered)
        #[arg(long, value_name = "RELAYS", value_parser = word_of(CensusScope::EVERY, CensusScope::as_str))]
        scope: Option<CensusScope>,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// The events of each month that were seen on the relays of one group alone: one host, one country, one software
    OneGroup {
        #[command(flatten)]
        asked: Asked,
        /// One row for each group of this property, the most events first (default: one row for each property)
        #[arg(long, value_name = "PROPERTY", value_parser = word_of(Common::EVERY, Common::as_str))]
        by: Option<Common>,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
    /// How much zap receipts state, by month, and by receiver, event or sender; no receipt proves a payment
    Zaps {
        #[command(flatten)]
        asked: Asked,
        /// One row a month for each target of this type: p the receivers, e the zapped events, P the stated senders
        #[arg(long, value_enum, value_name = "TYPE")]
        target_type: Option<ZapTarget>,
        /// The rows of one key or one event: hex, npub1…, nprofile1…, note1… or nevent1…
        // Text, not a parsed value, as in `EventArgs`: it can be an nsec1… key.
        #[arg(long, value_name = "REF")]
        target: Option<String>,
        #[command(flatten)]
        page: Page,
        #[command(flatten)]
        file: AsFile,
    },
}

/// A word of the documents: one of `every`, as `word` writes it.
fn word_of<T: Copy + Send + Sync + 'static, const N: usize>(
    every: [T; N],
    word: fn(T) -> &'static str,
) -> impl TypedValueParser<Value = T> {
    PossibleValuesParser::new(every.map(word)).try_map(move |said| {
        let mut every = every.into_iter();
        every.find(|v| word(*v) == said).ok_or("no such word")
    })
}

/// What a target of `stats zaps` is, by the name of its tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum ZapTarget {
    #[value(name = "p")]
    Receiver,
    #[value(name = "e")]
    Event,
    #[value(name = "P")]
    Sender,
}

impl From<ZapTarget> for doc::ZapTarget {
    fn from(target: ZapTarget) -> doc::ZapTarget {
        match target {
            ZapTarget::Receiver => doc::ZapTarget::Receiver,
            ZapTarget::Event => doc::ZapTarget::Event,
            ZapTarget::Sender => doc::ZapTarget::Sender,
        }
    }
}

/// One relay, of a question that is about one or about every one.
#[derive(clap::Args, Debug)]
pub(crate) struct OfRelay {
    /// The rows of one relay
    #[arg(long, value_name = "URL")]
    pub(crate) relay: Option<String>,
}

/// The `sort` of `stats spot-checks`, in the words of the API.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub(crate) enum SpotCheckSort {
    NotServedShare,
    ServedShare,
    Relay,
}

impl StatsCmd {
    /// The form of the items; the one relay has more than one list, so it takes no `--format`.
    pub(crate) fn file(&self) -> Option<&AsFile> {
        match self {
            StatsCmd::Events { file, .. }
            | StatsCmd::Cited { file, .. }
            | StatsCmd::Replication { file, .. }
            | StatsCmd::Authors { file, .. }
            | StatsCmd::AuthorVolume { file, .. }
            | StatsCmd::Delay { file, .. }
            | StatsCmd::Deletions { file, .. }
            | StatsCmd::Overlap { file, .. }
            | StatsCmd::Summary { file, .. }
            | StatsCmd::ArrivalSpread { file, .. }
            | StatsCmd::SpotChecks { file, .. }
            | StatsCmd::DeletionCompliance { file, .. }
            | StatsCmd::NoHolderLeft { file, .. }
            | StatsCmd::SelectiveAbsence { file, .. }
            | StatsCmd::RelayReach { file, .. }
            | StatsCmd::RelayCensus { file, .. }
            | StatsCmd::OneGroup { file, .. }
            | StatsCmd::Zaps { file, .. } => Some(file),
            StatsCmd::Relay { .. } => None,
        }
    }

    /// The question in the words of the documents, the periods of its answer, where it has some, and its insert day.
    pub(crate) fn asked(&self) -> (Question, Option<&Periods>, Option<Date>) {
        let (question, asked) = match self {
            StatsCmd::Cited { as_of, .. } => return (Question::Cited, None, *as_of),
            StatsCmd::Events { asked, .. } => (Question::Events, asked),
            StatsCmd::Replication {
                asked, count_by, ..
            } => (Question::Replication((*count_by).into()), asked),
            StatsCmd::Authors { asked, .. } => (Question::Authors, asked),
            StatsCmd::AuthorVolume { asked, .. } => (Question::AuthorVolume, asked),
            StatsCmd::Delay { asked, .. } => (Question::Delay, asked),
            StatsCmd::Deletions { asked, .. } => (Question::Deletions, asked),
            StatsCmd::Overlap { asked, .. } => (Question::Overlap, asked),
            StatsCmd::Relay { asked, .. } => (Question::Relay, asked),
            StatsCmd::Summary { asked, .. } => (Question::Summary, asked),
            StatsCmd::ArrivalSpread { asked, .. } => (Question::ArrivalSpread, asked),
            StatsCmd::SpotChecks { asked, .. } => (Question::SpotChecks, asked),
            StatsCmd::DeletionCompliance { asked, .. } => (Question::DeletionCompliance, asked),
            StatsCmd::NoHolderLeft { asked, .. } => (Question::NoHolderLeft, asked),
            StatsCmd::SelectiveAbsence { asked, .. } => (Question::SelectiveAbsence, asked),
            StatsCmd::RelayCensus { asked, .. } => (Question::RelayCensus, asked),
            StatsCmd::OneGroup { asked, .. } => (Question::OneGroup, asked),
            StatsCmd::Zaps { asked, .. } => (Question::Zaps, asked),
            StatsCmd::RelayReach { as_of, .. } => {
                return (Question::RelayReach, None, as_of.as_of);
            }
        };
        (question, Some(&asked.range), asked.as_of.as_of)
    }
}

/// The other period of a question that has a number for the change.
#[derive(clap::Args, Debug)]
pub(crate) struct Against {
    /// Add the numbers of another period and the change: of the period before, or of the same one a year before
    #[arg(long, value_enum, value_name = "PERIOD")]
    pub(crate) compare: Option<Compare>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Compare {
    Previous,
    Year,
}

impl From<Compare> for doc::Compare {
    fn from(compare: Compare) -> doc::Compare {
        match compare {
            Compare::Previous => doc::Compare::Previous,
            Compare::Year => doc::Compare::Year,
        }
    }
}

/// The form of a list as a file, in place of the text and of `--json`.
#[derive(clap::Args, Debug, Default)]
pub(crate) struct AsFile {
    /// One row per item as CSV, under one header
    #[arg(long, value_enum, value_name = "FORM")]
    pub(crate) format: Option<FileForm>,
}

impl AsFile {
    /// Whether the list is asked as CSV, with `--json` or not.
    pub(crate) fn is_csv(&self, json: bool) -> Result<bool, Failure> {
        if json && self.format.is_some() {
            return Err(Failure::usage(
                "--format csv and --json are two forms of one list".into(),
                "a command prints one form".into(),
                vec!["leave out one of the two".into()],
            ));
        }
        Ok(self.format == Some(FileForm::Csv))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum FileForm {
    Csv,
}

/// The flags of every question about periods.
#[derive(clap::Args, Debug)]
pub(crate) struct Asked {
    #[command(flatten)]
    pub(crate) range: Periods,
    #[command(flatten)]
    pub(crate) as_of: AsOf,
}

#[derive(clap::Args, Debug)]
pub(crate) struct AsOf {
    /// The answer as it was with this insert day, YYYY-MM-DD, as the last one included
    #[arg(long, value_name = "DAY", value_parser = parse_insert_day)]
    pub(crate) as_of: Option<Date>,
}

fn parse_insert_day(text: &str) -> Result<Date, String> {
    Date::parse_day(text).ok_or_else(|| format!("\"{text}\" is not an insert day YYYY-MM-DD"))
}

#[derive(clap::Args, Debug)]
pub(crate) struct Kinds {
    /// Kinds, comma-separated
    #[arg(long, value_name = "KIND", value_delimiter = ',')]
    pub(crate) kinds: Vec<u16>,
}

/// What a row of a question by kind counts together, and the order of the rows.
#[derive(clap::Args, Debug)]
pub(crate) struct KindGroups {
    /// What a row counts together (default kind)
    #[arg(long, value_enum)]
    pub(crate) by: Option<GroupedBy>,
    #[command(flatten)]
    pub(crate) families: Families,
    #[command(flatten)]
    pub(crate) order: Order,
}

#[derive(clap::Args, Debug)]
pub(crate) struct Order {
    /// start: the oldest first (default); events: the most events first, within one period
    #[arg(long, value_enum)]
    pub(crate) sort: Option<Sort>,
}

#[derive(clap::Args, Debug)]
pub(crate) struct Families {
    /// The kinds of these families, comma-separated
    #[arg(long, value_name = "FAMILY", value_delimiter = ',', conflicts_with = "kinds", value_parser = family())]
    pub(crate) family: Vec<Family>,
}

fn family() -> impl TypedValueParser<Value = Family> {
    let words = PossibleValuesParser::new(Family::ALL.map(Family::as_str));
    words.try_map(|word| {
        let family = Family::ALL.into_iter().find(|f| f.as_str() == word);
        family.ok_or("not a family")
    })
}

fn headline() -> impl TypedValueParser<Value = Headline> {
    let words = PossibleValuesParser::new(Headline::ALL.map(Headline::as_str));
    words.try_map(|word| {
        let headline = Headline::ALL.into_iter().find(|h| h.as_str() == word);
        headline.ok_or("not a headline")
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum GroupedBy {
    Kind,
    Nip,
    Family,
    All,
}

impl From<GroupedBy> for doc::By {
    fn from(by: GroupedBy) -> doc::By {
        match by {
            GroupedBy::Kind => doc::By::Kind,
            GroupedBy::Nip => doc::By::Nip,
            GroupedBy::Family => doc::By::Family,
            GroupedBy::All => doc::By::All,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Sort {
    Start,
    Events,
}

/// `kinds`: the registry, or the kinds asked for.
#[derive(clap::Args, Debug)]
pub(crate) struct KindsArgs {
    #[command(flatten)]
    pub(crate) kinds: Kinds,
    #[command(flatten)]
    pub(crate) families: Families,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum EventsPeriod {
    Day,
    Month,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Period {
    Day,
    Week,
    Month,
}

impl From<EventsPeriod> for doc::Period {
    fn from(period: EventsPeriod) -> doc::Period {
        match period {
            EventsPeriod::Day => doc::Period::Day,
            EventsPeriod::Month => doc::Period::Month,
        }
    }
}

impl From<Period> for doc::Period {
    fn from(period: Period) -> doc::Period {
        match period {
            Period::Day => doc::Period::Day,
            Period::Week => doc::Period::Week,
            Period::Month => doc::Period::Month,
        }
    }
}

/// Which of the cited events `stats cited` lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Only {
    Stored,
}

impl From<Only> for doc::Only {
    fn from(only: Only) -> doc::Only {
        match only {
            Only::Stored => doc::Only::Stored,
        }
    }
}

/// How an event refers to another one, for `stats cited`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Reference {
    Any,
    Reply,
    Quote,
    Reaction,
    Repost,
    Zap,
}

impl From<Reference> for doc::Reference {
    fn from(reference: Reference) -> doc::Reference {
        match reference {
            Reference::Any => doc::Reference::Any,
            Reference::Reply => doc::Reference::Reply,
            Reference::Quote => doc::Reference::Quote,
            Reference::Reaction => doc::Reference::Reaction,
            Reference::Repost => doc::Reference::Repost,
            Reference::Zap => doc::Reference::Zap,
        }
    }
}

/// What `stats replication` counts per event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub(crate) enum CountBy {
    SeenAtAnyTime,
    HeldAtLastAudit,
    ContentGroups,
}

impl From<CountBy> for Counted {
    fn from(count_by: CountBy) -> Counted {
        match count_by {
            CountBy::SeenAtAnyTime => Counted::SeenAtAnyTime,
            CountBy::HeldAtLastAudit => Counted::HeldAtLastAudit,
            CountBy::ContentGroups => Counted::ContentGroups,
        }
    }
}

/// A share: 0 to 1, never NaN.
fn parse_share(text: &str) -> Result<f64, String> {
    text.parse()
        .ok()
        .filter(|share| (0.0..=1.0).contains(share))
        .ok_or_else(|| format!("\"{text}\" is not a share from 0 to 1"))
}
