-- The floor set of the run {run}, the keys with a score above 1 / nodes, with what an assertion says of each
-- (docs/spec/nip85.md#events), by key: the order of the table, so no row waits for a sort and no other key is read.
SELECT pubkey, rank, followers, first_ca, posts, replies, reactions_recd, reports_recd, reports_sent
FROM rank
WHERE run = {run:UInt32} AND below = 0
ORDER BY pubkey
