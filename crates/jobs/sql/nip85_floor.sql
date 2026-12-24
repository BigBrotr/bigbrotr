-- The floor set of the run {run}, its {floor} first keys, with what an assertion says of each
-- (docs/spec/nip85.md#events), by key: the order of the table, so no row waits for a sort.
SELECT pubkey, rank, followers, first_ca, posts, replies, reactions_recd, reports_recd, reports_sent
FROM rank
WHERE run = {run:UInt32} AND position <= {floor:UInt32}
ORDER BY pubkey
