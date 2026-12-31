//! How fast does an event spread to other relays?

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::live_arrival::LIVE_ARRIVAL;
use super::{Cell, Count, Line, Order, Question, Row, Rows, Takes, Word};

pub(super) const COUNT: Count = Count {
    table: "arrival_spread",
    row: "The events that came live from two relays or more within 7 days, by the time from the first of these arrivals to the last, by the clock of this host. The time does not say how an event came to a relay: clients send to many, and some relays copy.",
    columns: &[
        ("month", "Date", "First day of the month of created_at."),
        ("kind", "UInt16", "Kind of the events."),
        (
            "relays_from",
            "UInt8",
            "They came from so many relays or more, and from fewer than the next step: 2, 3, 5, 10, 20, 50. The time grows with it: never add two steps.",
        ),
        (
            "under_ms",
            "UInt32",
            "First to last arrival took less than so many milliseconds, a power of 2, and not less than half of it; 1: under 1 ms.",
        ),
    ],
    waits_days: 8,
    reads: &LIVE_ARRIVAL,
    // The arrivals of 7 days are 604,800,000 ms. A step of the time doubles, so a middle value read from the steps is
    // wrong by less than a factor of 2.
    insert: "\
INSERT INTO arrival_spread
SELECT {fill:UInt64}, toDate(intDiv(first, 86400000)) AS day, month, kind,
       roundDown(length(within), [2, 3, 5, 10, 20, 50]) AS relays_from,
       greatest(1, 2 * roundToExp2(arrayMax(within) - first)) AS under_ms, count() AS events
FROM (
  SELECT any(month) AS month, any(kind) AS kind, mapValues(minMap(map(canonical, at_ms))) AS arrivals,
         arrayMin(arrivals) AS first, arrayFilter(at -> at <= first + 604800000, arrivals) AS within
  FROM live_arrival(map = {map:UInt32}, first = {first:Date}, last = {last:Date}, from_s = {from_s:UInt64},
                    to_s = {to_s:UInt64}, from_id = {from_id:String}, to_id = {to_id:String})
  GROUP BY created_at, id
  HAVING length(within) >= 2)
WHERE day BETWEEN {first:Date} AND {last:Date}
GROUP BY ALL
SETTINGS optimize_aggregation_in_order = 1",
};

/// The steps of the number of relays, as the count has them.
const RELAYS: [u8; 6] = [2, 3, 5, 10, 20, 50];

pub(super) const QUESTION: Question = Question {
    name: "arrival-spread",
    asks: "How fast does an event spread to other relays?",
    how: &[
        "Live arrivals at this installation only: the time from the first relay that sent an event while this installation listened to the last one that did within 7 days, by the clock of its host. An event that one relay alone sent live is not here.",
        "The time does not say how an event came to a relay: clients send to many relays, others send it again, and some relays copy events from others.",
        "It grows with the number of the relays, so two steps of that number never make one. A time is known by its step, and the steps double: under 512 ms is from 256 to 512 ms.",
        "An event counts 8 days after it came first, so the last days have no number yet.",
    ],
    count: &COUNT,
    takes: &[Takes::Months, Takes::Kinds],
    example: "--month 2026-11 --kinds 1",
    // The first step at which that part of the events is there: the nearest rank, with no value between two steps.
    select: "\
SELECT formatDateTime(month, '%Y-%m') AS month, kind, relays_from, sum(n) AS events,
       quantileExactWeighted(0.5)(under_ms, n) AS half_under_ms, quantileExactWeighted(0.95)(under_ms, n) AS most_under_ms,
       max(under_ms) AS all_under_ms, arraySort(groupArray((under_ms, n))) AS steps
FROM (
  SELECT month, kind, relays_from, under_ms, toUInt64(sum(events)) AS n FROM bb.arrival_spread
  WHERE day <= {to:Date} AND month BETWEEN {since:Date} AND {until:Date}
    AND (empty({kinds:Array(UInt16)}) OR has({kinds:Array(UInt16)}, kind))
  GROUP BY ALL HAVING sum(events) > 0)
GROUP BY month, kind, relays_from",
    orders: &[
        Order {
            word: "newest",
            by: "month DESC, events DESC, kind, relays_from",
        },
        Order {
            word: "events",
            by: "events DESC, month DESC, kind, relays_from",
        },
    ],
    rows: Rows::of::<Spread>(),
    then: &["delay", "replication", "events"],
};

/// The events of one month and kind that came from about as many relays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Spread {
    /// The month of `created_at`, `YYYY-MM`.
    pub month: String,
    pub kind: u16,
    /// They came live from so many relays or more, and from fewer than the next step: 2, 3, 5, 10, 20, 50.
    pub relays_from: u8,
    pub events: u64,
    /// For half of the events the time from the first arrival to the last was less than so many milliseconds, and not less than
    /// half of it. 1: under 1 ms.
    pub half_under_ms: u32,
    /// The same for 95 % of them.
    pub most_under_ms: u32,
    /// The same for all of them.
    pub all_under_ms: u32,
    /// Each step of the time with its events: `[under_ms, events]`, the shortest first; a step with no event is not here.
    pub steps: Vec<(u32, u64)>,
}

impl Spread {
    fn relays(&self) -> Cell {
        let next = RELAYS.into_iter().find(|step| *step > self.relays_from);
        Cell::Relays(self.relays_from, next.map(|next| next - 1))
    }
}

impl Row for Spread {
    const COLUMNS: &'static [(&'static str, fn(&Spread) -> Cell)] = &[
        ("Month", |row| Cell::Month(row.month.clone())),
        ("Kind", |row| Cell::Kind(row.kind)),
        ("Relays", Spread::relays),
        ("Events", |row| Cell::Events(row.events)),
        ("Half within", |row| Cell::Under(row.half_under_ms)),
        ("95 % within", |row| Cell::Under(row.most_under_ms)),
    ];

    const BY_MONTH: &'static str = "Half of the events within, by the number of their relays";

    fn said(&self) -> Vec<Word> {
        vec![
            Word::Cell(Cell::Under(self.half_under_ms)),
            Word::Text(" from the first arrival to the last, for half of the "),
            Word::Cell(Cell::Events(self.events)),
            Word::Text(" events of "),
            Word::Cell(Cell::Kind(self.kind)),
            Word::Text(" of "),
            Word::Cell(Cell::Month(self.month.clone())),
            Word::Text(" that came live from "),
            Word::Cell(self.relays()),
        ]
    }

    fn by_month(&self) -> (String, Cell, Cell) {
        (
            self.month.clone(),
            self.relays(),
            Cell::Under(self.half_under_ms),
        )
    }

    const PICTURE: [&'static str; 2] = [
        "events that came live, by the number of relays that sent them",
        "time from the first relay to the last one",
    ];

    fn line(&self) -> Line {
        Line {
            of: self.relays(),
            events: self.events,
            within_ms: [self.half_under_ms, self.most_under_ms, self.all_under_ms],
        }
    }
}
