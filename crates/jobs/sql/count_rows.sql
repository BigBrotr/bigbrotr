-- The rows of the table {tbl} with the insert days {d1} to {d2}, which its column {day} has, per cell of {width} seconds of `created_at`,
-- each cell named by its first second (docs/spec/statistics.md#slices). Rows, not distinct keys: a slice bounds what a
-- statement reads, and a copy not merged yet is read too.
SELECT intDiv(created_at, {width:UInt64}) * {width:UInt64} AS cell, count() AS n
FROM {tbl:Identifier}
WHERE {day:Identifier} BETWEEN {d1:UInt16} AND {d2:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
GROUP BY cell
