-- What the installation has of the follow graph at a cut (docs/spec/data.md#export): the last insert day of the follow
-- lists with the rebuilds of their table, whether a list with known follows is there, the newest converged run up to the
-- cut, 0 when its keys are gone (`rank` holds those of two runs, and both can be of later cuts), and the newest run.
SELECT
  assumeNotNull((SELECT (max(done_insert_day), max(epoch), countIf(state = 'ok')) FROM derived_state FINAL
                 WHERE tbl = 'list_span')) AS lists,
  assumeNotNull((SELECT count() FROM (SELECT 1 FROM list_span WHERE kind = 3 AND target = toFixedString('', 32)
                                        AND tags_known = 1 LIMIT 1))) AS has_lists,
  assumeNotNull((SELECT max(run) FROM rank WHERE run IN (
    SELECT run FROM rank_runs FINAL WHERE converged = 1 AND as_of <= {as_of:UInt16}))) AS run,
  assumeNotNull((SELECT max(run) FROM rank_runs WHERE as_of <= {as_of:UInt16})) AS last_run
