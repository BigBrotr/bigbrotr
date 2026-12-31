-- The rows of the table {tbl} with the insert days {d1} to {d2}, per cell of {width} seconds of `created_at`,
-- each cell named by its first second (docs/spec/statistics.md#slices). The time before 2020 is one cell, and so is the
-- time from 2040 on, as in `mon()`: a relay sends any `created_at`, and maintain holds the cells. Rows, not distinct
-- keys: a slice bounds what a statement reads, and a copy not merged yet is read too.
SELECT multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 2208988800,
               intDiv(created_at, {width:UInt64}) * {width:UInt64}) AS cell, count() AS n
FROM {tbl:Identifier}
WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
GROUP BY cell
