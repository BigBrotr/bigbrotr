//! The statistics questions, each declared once (docs/spec/api.md#res-stats-index): the theme that groups it, what its
//! numbers count, and its sentence, the value of `meaning` of its document: what is counted, on which axis and among what.

/// The group of a question on a page: the tokens of docs/spec/web.md#stats-index.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Size,
    Keys,
    Relays,
    Spread,
    Speed,
    Removal,
    Outbox,
    Protocol,
    Money,
}

/// Which events a count takes (docs/spec/api.md#denominators). The sentence of the question says the same word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counted {
    /// Every event that was observed, also when it was later replaced, deleted, vanished or expired.
    Published,
    /// The current versions with no deletion, vanish or expiration mark at the time of the read.
    Standing,
    /// The question counts no events.
    NoEvents,
}

/// One statistics question.
#[derive(Clone, Copy, Debug)]
pub struct StatsQuestion {
    /// The name of its document after `stats.`.
    pub name: &'static str,
    pub theme: Theme,
    pub counted: Counted,
    pub meaning: &'static str,
}

/// One type for each sentence, with one variant: the sentence is the same in every answer of a release and no other
/// string reads as it.
macro_rules! meanings {
    ($($name:ident = $question:literal, $theme:ident, $counted:ident, $text:literal;)*) => {
        $(
            /// The value of `meaning`: the sentence that says what the numbers count, on which axis and among what.
            #[derive(
                Clone,
                Copy,
                Debug,
                PartialEq,
                Eq,
                serde::Serialize,
                serde::Deserialize,
                schemars::JsonSchema,
            )]
            pub enum $name {
                #[serde(rename = $text)]
                Sentence,
            }
        )*

        /// Every statistics question that has a document.
        pub const QUESTIONS: &[StatsQuestion] = &[$(StatsQuestion {
            name: $question,
            theme: Theme::$theme,
            counted: Counted::$counted,
            meaning: $text,
        },)*];
    };
}

meanings! {
    EventsMeaning = "events", Size, Published,
        "Published events by kind, NIP or family, or all together, and by the day or month of their created_at, among the events that this installation stored.";
    ReplicationMeaning = "replication", Spread, Published,
        "Published events by kind and month of created_at, by the number of relays on which this installation saw each one at any time; with count_by content_groups, by the number of distinct content groups of these relays.";
    AuthorsMeaning = "authors", Keys, Published,
        "Authors with a published event in a day, week or month of created_at, among the authors that this installation stored; a key with only gift wraps is no author.";
    AuthorVolumeMeaning = "author_volume", Keys, Published,
        "Authors with a published event of a kind, a NIP or a family in a month of created_at, and how those events are spread over them, among the events that this installation stored; an author counts once in each group, and kind 1059 is left out.";
    DelayMeaning = "delay", Speed, Published,
        "Published events by kind and month of created_at, by the time from created_at to their first live arrival at this installation.";
    DeletionsMeaning = "deletions", Removal, Published,
        "Published deletion and vanish requests by month of created_at, among the events that this installation stored.";
    OverlapMeaning = "overlap", Spread, Published,
        "Pairs of relays by month of created_at, by the published events that this installation saw on both.";
    RelayMeaning = "relay", Relays, Published,
        "One relay, by the published events that this installation saw on it.";
    ArrivalSpreadMeaning = "arrival_spread", Speed, Published,
        "\"Arrival spread across relays\": for one published event, the time between its first and its last local live arrival on distinct relays within H = 7 days of the first one.";
    SpotChecksMeaning = "spot_checks", Removal, NoEvents,
        "\"Answers to id checks\": what a relay did when a spot check asked it for an id by id.";
    DeletionComplianceMeaning = "deletion_compliance", Removal, Published,
        "For each valid deletion request and each relay R that held a target, a published event, when the request reached R: what R did after it.";
    NoHolderLeftMeaning = "no_holder_left", Removal, Published,
        "\"No audited holder still has it\": published events whose copy is gone from every relay seen holding them, each holder audited after its first sighting there.";
    SelectiveAbsenceMeaning = "selective_absence", Removal, Standing,
        "\"Author-selective absence\": standing events that relay R was expected to hold and does not, counted per (relay, kind) and per (relay, author, kind), so that an author whose events are missing on R while R keeps the events of others stands out.";
    RelayReachMeaning = "relay_reach", Relays, NoEvents,
        "Two numbers per relay, each \"from this installation\", never combined into one score. Availability: reachable time over judged time. Latency: the median of the census open and read times of the window.";
    ZapsMeaning = "zaps", Money, Published,
        "\"Receipt amounts (unverified)\": the amounts that published kind 9735 zap receipts state, per month and per receiver, zapped event and stated sender.";
}
