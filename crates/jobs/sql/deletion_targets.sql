-- The distinct targets {p} to {q} of the requests' own authors (docs/spec/statistics.md#deletion-log): the event ids that
-- are stored, those that are not, the coordinates and the authors who asked to vanish. An event has one author, so no id
-- counts twice in the first number. The keys come in the order of the table, so no state grows with them: a thread holds
-- one block of them, of 1 MB in place of 50.
SELECT
  assumeNotNull((SELECT countIf(last.found = 2)
                 FROM (SELECT max(hit) AS last FROM deletion WHERE tk = 'e' AND target BETWEEN unhex({p:String}) AND unhex({q:String})
                       GROUP BY tk, target, author))),
  assumeNotNull((SELECT countIf(last.found = 0)
                 FROM (SELECT max(hit) AS last FROM deletion WHERE tk = 'e' AND target BETWEEN unhex({p:String}) AND unhex({q:String})
                       GROUP BY tk, target))),
  assumeNotNull((SELECT count()
                 FROM (SELECT target FROM deletion WHERE tk = 'a' AND target BETWEEN unhex({p:String}) AND unhex({q:String})
                         AND splitByChar(':', target)[2] = lower(hex(author))
                       GROUP BY tk, target))),
  assumeNotNull((SELECT count()
                 FROM (SELECT target FROM deletion WHERE tk = 'v' AND target BETWEEN unhex({p:String}) AND unhex({q:String})
                       GROUP BY tk, target)))
SETTINGS optimize_aggregation_in_order = 1, aggregation_in_order_max_block_bytes = 1000000
