-- The keys of one run of the ranking by position: the columns of `bb.rank` up to its run, whose row is in `rank_runs`
-- (docs/spec/data.md#export).
SELECT
  r.position AS k1,
  150 AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  lower(hex(r.pubkey)) AS pubkey,
  r.position AS position,
  r.rank AS rank,
  r.score AS score,
  r.followers AS followers,
  r.posts + r.replies AS notes,
  r.replies AS replies,
  r.reactions_recd AS reactions_recd,
  r.reports_recd AS reports_recd,
  r.reports_sent AS reports_sent,
  nullIf(r.first_ca, 18446744073709551615) AS first_created_at,
  r.run AS run
FROM rank AS r
WHERE r.run = {run:UInt32}
