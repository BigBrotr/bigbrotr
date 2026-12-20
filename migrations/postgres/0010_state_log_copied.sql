-- online
-- The copy mark of relay_state_log (docs/spec/data.md#postgresql, docs/spec/census.md#registry-writes): the census
-- alone copies each row to ClickHouse once, from the rows not yet copied, and marks the rows that it read once the
-- epoch of their copies is acknowledged. A row written before this file is not marked: the first copy of the census
-- compares it with ClickHouse, so a row that ClickHouse holds is marked and never sent again. The partial index holds
-- only the rows not yet copied, so the read of each round stays small. A constant default keeps the data file of the
-- table, so nothing is rewritten. No role and no grant: the one role bigbrotr owns it (docs/spec/code.md#isolation).

ALTER TABLE relay_state_log ADD COLUMN copied boolean NOT NULL DEFAULT false;

CREATE INDEX relay_state_log_not_copied ON relay_state_log (relay, at) WHERE NOT copied;
