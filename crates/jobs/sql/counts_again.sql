-- The months with an event that a removal took since the last count. What an event said is gone with it, so nobody can take it away:
-- the results that are made from events count such a month again.
SELECT DISTINCT multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(toDateTime(created_at, 'UTC'))) AS month
FROM removed_copies WHERE removal > {removal_before:UInt64} AND removal <= {removal:UInt64} ORDER BY month
