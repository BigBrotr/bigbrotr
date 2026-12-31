//! How fast does an event spread to other relays?

use super::Count;
use super::live_arrival::LIVE_ARRIVAL;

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
