//! The sentence of each statistics question, the value of `meaning` of its document: what is counted, on which axis and
//! among what (docs/spec/api.md#res-stats). One list, so a question has one sentence on every surface.

/// One type for each sentence, with one variant: the sentence is the same in every answer of a release and no other
/// string reads as it.
macro_rules! meanings {
    ($($name:ident = $question:literal, $text:literal;)*) => {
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

        /// Each question, by the name of its document after `stats.`, with its sentence.
        pub const MEANINGS: &[(&str, &str)] = &[$(($question, $text),)*];
    };
}

meanings! {
    EventsMeaning = "events",
        "Events by kind and by the day or month of their created_at, among the events that this installation stored.";
    ReplicationMeaning = "replication",
        "Events by kind and month of created_at, by the number of relays on which this installation saw each one at any time; with count_by content_groups, by the number of distinct content groups of these relays.";
    AuthorsMeaning = "authors",
        "Authors with an event in a day, week or month of created_at, among the authors that this installation stored; a key with only events of the kinds that one-time keys sign is no author.";
    CitedMeaning = "cited",
        "The most cited events of one insert day: how many different authors, the author of the event left out, referred to each one in the events that reached this installation on that day. An author is a key, and one person can hold many.";
    DelayMeaning = "delay",
        "Events by kind and month of created_at, by the time from created_at to their first live arrival at this installation, by the clock of its host, also while that clock was wrong.";
    DeletionsMeaning = "deletions",
        "Deletion and vanish requests by month of created_at, among the events that this installation stored.";
    OverlapMeaning = "overlap",
        "Pairs of relays by month of created_at, by the events that this installation saw on both.";
    RelayMeaning = "relay",
        "One relay, by the events that this installation saw on it.";
    ArrivalSpreadMeaning = "arrival_spread",
        "\"Arrival spread across relays\": for one event, the time between its first and its last local live arrival on distinct relays within H = 7 days of the first one, by the clock of this host, also while that clock was wrong.";
    SpotChecksMeaning = "spot_checks",
        "\"Answers to id checks\": what a relay did when a spot check asked it for an id by id.";
    DeletionComplianceMeaning = "deletion_compliance",
        "For each valid deletion request and each relay R that held a target when the request reached R: what R did after it.";
    NoHolderLeftMeaning = "no_holder_left",
        "\"No audited holder still has it\": events whose copy is gone from every relay seen holding them, each holder audited after its first sighting there.";
    SelectiveAbsenceMeaning = "selective_absence",
        "\"Author-selective absence\": events that relay R was expected to hold and does not, counted per (relay, kind) and per (relay, author, kind), so that an author whose events are missing on R while R keeps the events of others stands out.";
    RelayReachMeaning = "relay_reach",
        "Two numbers per relay, each \"from this installation\", never combined into one score. Availability: reachable time over judged time. Latency: the median of the census open and read times of the window.";
    ZapsMeaning = "zaps",
        "\"Receipt amounts (unverified)\": the amounts that kind 9735 zap receipts state, per month and per receiver, zapped event and stated sender.";
}
