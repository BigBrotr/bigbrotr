//! Which events are missing on a relay that was expected to hold them, and whose?

use super::{
    Column, Count, KIND, LIVE_ARRIVAL, MONTH, Months, Of, Order, Picture, Question, RELAY, Takes,
};

const NOT_AUDITED: &str = "none of the expected events was audited";

const EXPECTED: Column = Column {
    name: "expected",
    head: "Expected",
    of: Of::Events,
    means: "The events that the relay was expected to hold.",
};
const MISSING_SHARE: Column = Column {
    name: "missing_share",
    head: "Missing",
    of: Of::Known(&Of::Share, NOT_AUDITED),
    means: "The part of the expected events that it never gave or that an audit found gone.",
};
const NEVER_GIVEN: Column = Column {
    name: "refused_or_never",
    head: "Never given",
    of: Of::Known(&Of::Events, NOT_AUDITED),
    means: "Of the expected events, those that the relay did not give when it was asked.",
};
const REMOVED: Column = Column {
    name: "removed",
    head: "Removed",
    of: Of::Known(&Of::Events, NOT_AUDITED),
    means: "Of the audited events, those that it gave before and that an audit found gone, with no cause that a NIP allows.",
};
const AUDITED: Column = Column {
    name: "audited",
    head: "Audited",
    of: Of::Events,
    means: "Of the expected events, those of which an audit says whether they are there.",
};

const TAKES: &[Takes] = &[
    Takes::Months,
    Takes::Relay,
    Takes::Kinds,
    Takes::Share(
        "author_share",
        0.9,
        "An author stands out from this missing share",
    ),
    Takes::Share(
        "relay_share",
        0.1,
        "Where the relay misses less than this of all",
    ),
];

/// Its statement, in two steps, is not in this trial: how a period is counted is the other half of part 3.
const COUNT: Count = Count {
    table: "selective_absence",
    row: "The events that a relay was expected to hold and does not. It does not say why.",
    columns: &[MONTH, RELAY, KIND, EXPECTED, NEVER_GIVEN, REMOVED, AUDITED],
    waits_days: 0,
    reads: &LIVE_ARRIVAL,
    insert: "",
};

const HOW: &[&str] = &[
    "An event is expected on a relay when its author had declared the relay to write to and wrote to the other declared ones, or when the relay had given it before; when three other relays gave it; and when the relay was asked for that time after the event existed.",
    "Left out: events that were replaced, deleted or have expired, events above a size that the relay states, and events older than what the relay keeps.",
    "An event can be missing for causes that no number here tells apart: the client of the author may not have sent it, the relay may admit writes per author, or a removal can have a cause that no event records.",
    "An author stands out on a relay with 20 expected events or more, on 5 days or more, when almost all of them are missing there while the relay has almost all of the others.",
    "A month is counted after its end, and again when its numbers move.",
];

pub(crate) const QUESTION: Question = Question {
    name: "selective-absence",
    asks: "Which share of the events that a relay was expected to hold is missing on it?",
    how: HOW,
    count: &COUNT,
    takes: TAKES,
    example: "--month 2026-11 --relay wss://nos.lol",
    columns: &[
        MONTH,
        RELAY,
        KIND,
        EXPECTED,
        MISSING_SHARE,
        NEVER_GIVEN,
        REMOVED,
        AUDITED,
        Column {
            name: "authors_standing_out",
            head: "Authors that stand out",
            of: Of::Known(&Of::Events, NOT_AUDITED),
            means: "The authors with author_share or more of their events missing here, where the relay misses less than relay_share of all.",
        },
    ],
    select: "\
SELECT month, relay, kind, expected, missing_share, refused_or_never, removed, audited,
       if(isNull(missing_share), NULL, if(missing_share < {relay_share:Float64}, n, 0)) AS authors_standing_out
FROM (
  SELECT month, relay, kind, expected, missing_share, refused_or_never, removed, audited FROM bb.selective_absence
  WHERE month BETWEEN {since:Date} AND {until:Date} AND ({relay:String} = '' OR relay = {relay:String})
    AND (empty({kinds:Array(UInt16)}) OR has({kinds:Array(UInt16)}, kind))) AS cells
LEFT JOIN (
  SELECT month, relay, kind, count() AS n FROM bb.selective_absence_author
  WHERE month BETWEEN {since:Date} AND {until:Date} AND missing_share >= {author_share:Float64}
  GROUP BY month, relay, kind) AS authors USING (month, relay, kind)",
    orders: &[
        Order { word: "newest", by: "month DESC, expected DESC, relay, kind" },
        Order { word: "missing", by: "missing_share DESC NULLS LAST, month DESC, relay, kind" },
    ],
    says: "{missing_share} of the {expected} events of {kind} of {month} that {relay} was expected to hold are missing there",
    months: Months::Numbers {
        says: "The expected events, and those that are missing",
        of: &["expected", "missing_share", "refused_or_never", "removed", "audited"],
    },
    picture: Picture::OverTime {
        number: "missing_share",
        says: "part of the expected events that is missing",
    },
    then: &["selective-absence-authors", "spot-checks", "no-holder-left"],
};

pub(crate) const AUTHORS: Question = Question {
    name: "selective-absence-authors",
    asks: "Whose events are missing on a relay that keeps those of others?",
    how: HOW,
    count: &COUNT,
    takes: TAKES,
    example: "--month 2026-11 --relay wss://nos.lol",
    columns: &[
        MONTH,
        RELAY,
        Column { name: "author", head: "Author", of: Of::Author, means: "Public key of the author." },
        KIND,
        EXPECTED,
        MISSING_SHARE,
        NEVER_GIVEN,
        REMOVED,
        AUDITED,
        Column {
            name: "days",
            head: "Days",
            of: Of::Events,
            means: "The days of the expected events: twenty events of one day are one failure of one client.",
        },
    ],
    select: "\
SELECT month, relay, author, kind, expected, missing_share, refused_or_never, removed, audited, toUInt64(days) AS days
FROM bb.selective_absence_author
WHERE month BETWEEN {since:Date} AND {until:Date} AND ({relay:String} = '' OR relay = {relay:String})
  AND (empty({kinds:Array(UInt16)}) OR has({kinds:Array(UInt16)}, kind)) AND missing_share >= {author_share:Float64}
  AND (month, relay, kind) IN (
    SELECT month, relay, kind FROM bb.selective_absence
    WHERE month BETWEEN {since:Date} AND {until:Date} AND missing_share < {relay_share:Float64})",
    orders: &[Order {
        word: "missing",
        by: "month DESC, missing_share * expected DESC, author, relay, kind",
    }],
    says: "{missing_share} of the {expected} events of {kind} that {author} wrote in {month} are missing on {relay}, which keeps those of others",
    months: Months::None,
    picture: Picture::None,
    then: &["selective-absence", "spot-checks"],
};
