-- online
-- The samples of an epoch in its journal row (docs/spec/data.md#postgresql): the `samples` rows of the final session
-- rows of the epoch, beside its sightings, so that the start of collect can write the samples of a final row that a
-- crash left without them (docs/spec/collect.md#start-stop-crash). A row written before this file has no samples: the
-- defaults give it 0 and no bytes. A constant default keeps the data file of the table, so nothing is rewritten.

ALTER TABLE epoch_journal
  ADD COLUMN m       integer NOT NULL DEFAULT 0,
  ADD COLUMN samples bytea NOT NULL DEFAULT '';
