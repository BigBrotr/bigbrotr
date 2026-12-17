-- online
-- The journal of an epoch of collect (docs/spec/flow.md#epoch, docs/spec/collect.md#start-stop-crash): one row per
-- epoch whose bodies are written and that is not acknowledged. The DDL is the one of docs/spec/data.md#postgresql. No
-- role and no grant: the one role bigbrotr owns it (docs/spec/code.md#isolation).

CREATE TABLE epoch_journal (             -- v0.2: one row per epoch of collect whose bodies are written and that is not acknowledged (flow.md#epoch); collect only: an import (v0.4) writes none
  epoch    bigint PRIMARY KEY,           -- the number of the epoch; a retry writes the row again; a writer numbers its next epoch above every batch and journal row
  ins      integer NOT NULL,             -- insert day of the epoch's sightings
  n        integer NOT NULL,             -- sightings in rows
  rows     bytea NOT NULL                -- n sightings of 87 B: kind 2, pubkey 32, created_at 8, id 32 (the events key), relay 4, method 1, first_seen 8 (ms); little-endian
);
