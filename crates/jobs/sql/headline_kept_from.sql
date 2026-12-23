-- The first day of the oldest month of created_at that author_kind counts, once it has lost the removed months up to the
-- second {removed}, the last one of the oldest of them; 1970-01-01 while it counts an event up to there: a removal
-- leaves its rows until the next rebuild (docs/spec/statistics.md#headline-log).
SELECT if(min(first_ca) <= {removed:UInt64}, 0,
          toUInt16(toStartOfMonth(toDateTime(least(min(first_ca), 4294967295), 'UTC')))) AS kept_from
FROM author_kind
