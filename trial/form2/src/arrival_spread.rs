//! How fast does an event spread to other relays?

use super::{
    Column, Count, KIND, LIVE_ARRIVAL, MONTH, Months, Of, Order, Picture, Question, Takes,
};

const RELAYS_FROM: Column = Column {
    name: "relays_from",
    head: "Relays",
    of: Of::Relays(&[2, 3, 5, 10, 20, 50]),
    means: "They came live from so many relays or more, and from fewer than the next step: 2, 3, 5, 10, 20, 50. The time grows with it: never add two steps.",
};

const COUNT: Count = Count {
    table: "arrival_spread",
    row: "The events that came live from two relays or more within 7 days, by the time from the first of these arrivals to the last, by the clock of this host. The time does not say how an event came to a relay: clients send to many, and some relays copy.",
    columns: &[
        MONTH,
        KIND,
        RELAYS_FROM,
        Column {
            name: "under_ms",
            head: "Within",
            of: Of::Under,
            means: "First to last arrival took less than so many milliseconds, a power of 2, and not less than half of it; 1: under 1 ms.",
        },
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

pub(crate) const QUESTION: Question = Question {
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
    columns: &[
        MONTH,
        KIND,
        RELAYS_FROM,
        Column { name: "events", head: "Events", of: Of::Events, means: "How many events." },
        Column {
            name: "half_under_ms",
            head: "Half within",
            of: Of::Under,
            means: "For half of the events the time from the first arrival to the last was less than so many milliseconds, and not less than half of it; 1: under 1 ms.",
        },
        Column { name: "most_under_ms", head: "95 % within", of: Of::Under, means: "The same for 95 % of them." },
        Column { name: "all_under_ms", head: "All within", of: Of::Under, means: "The same for all of them." },
        Column {
            name: "steps",
            head: "Steps",
            of: Of::Steps,
            means: "Each step of the time with its events: [under_ms, events], the shortest first; a step with no event is not here.",
        },
    ],
    // The first step at which that part of the events is there: the nearest rank, with no value between two steps.
    select: "\
SELECT month, kind, relays_from, sum(n) AS events,
       quantileExactWeighted(0.5)(under_ms, n) AS half_under_ms, quantileExactWeighted(0.95)(under_ms, n) AS most_under_ms,
       max(under_ms) AS all_under_ms, arraySort(groupArray((under_ms, n))) AS steps
FROM (
  SELECT month, kind, relays_from, under_ms, toUInt64(sum(events)) AS n FROM bb.arrival_spread
  WHERE day <= {to:Date} AND month BETWEEN {since:Date} AND {until:Date}
    AND (empty({kinds:Array(UInt16)}) OR has({kinds:Array(UInt16)}, kind))
  GROUP BY ALL HAVING sum(events) > 0)
GROUP BY month, kind, relays_from",
    orders: &[
        Order { word: "newest", by: "month DESC, events DESC, kind, relays_from" },
        Order { word: "events", by: "events DESC, month DESC, kind, relays_from" },
    ],
    says: "{half_under_ms} from the first arrival to the last, for half of the {events} events of {kind} of {month} that came live from {relays_from}",
    months: Months::Across {
        says: "Half of the events within, by the number of their relays",
        by: "relays_from",
        number: "half_under_ms",
    },
    picture: Picture::Within {
        of: "relays_from",
        events: "events",
        within: ["half_under_ms", "most_under_ms", "all_under_ms"],
        lines: "events that came live, by the number of relays that sent them",
        axis: "time from the first relay to the last one",
    },
    then: &["delay", "replication", "events"],
};
