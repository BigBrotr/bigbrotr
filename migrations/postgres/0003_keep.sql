-- online
-- The v0.3 coordination tables: endpoint, candidate, relay_state_log, derived, invariant_day, repeats,
-- migration_announce, part_snapshot, backup_proof, level_raise and alert_state. The DDL is the one of
-- docs/spec/data.md#postgresql. No role and no grant: the one role bigbrotr owns them (docs/spec/code.md#isolation).
-- relay_status.refused_since and relay_status.live_event_at need no statement: the v0.2 file already holds both.

CREATE TABLE endpoint (                  -- one row per (host, scheme, port, parent path): the scope of step 1 of the path test (the pair test writes no row)
  host         integer REFERENCES host(id),
  scheme       text NOT NULL CHECK (scheme IN ('ws', 'wss')),
  port         integer NOT NULL,
  parent       text NOT NULL DEFAULT '', -- the parent path of the tested URLs: '' at the root, '/relay' for /relay/x (census.md#alias-test)
  catch_all    boolean,                  -- alias test step 1; NULL = not tested, or no result yet
  catch_all_at timestamptz,              -- re-tested after 30 days
  random_access   text,                  -- what the random path of that step 1 answered, for the document rule (census.md#document-rule):
  random_event    boolean,               --   its access answer ('', 'auth', or the CLOSED prefix), whether it returned an event,
  random_doc_norm bytea,                 --   and the doc_norm of its NIP-11 document; all NULL when catch_all is not true, random_doc_norm also with no document
  PRIMARY KEY (host, scheme, port, parent)
);

CREATE TABLE candidate (                 -- URLs waiting for validation; no relay id yet
  url               text PRIMARY KEY,          -- canonical URL
  network           text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki')),
  discovered_at     timestamptz NOT NULL,
  discovered_source text NOT NULL,
  discovered_from   bytea,
  last_mentioned_at timestamptz NOT NULL,
  attempts          smallint NOT NULL DEFAULT 0,
  next_attempt_at   timestamptz,
  last_reason       text,
  status            text NOT NULL CHECK (status IN ('waiting', 'expired'))
);

CREATE TABLE relay_state_log (           -- every change of state, health or round outcome
  relay      integer REFERENCES relay(id),
  at         timestamptz NOT NULL,
  from_state text,
  to_state   text NOT NULL,
  health     text,
  round_outcome text CHECK (round_outcome IN ('answered', 'limited', 'failed', 'refused', 'unknown')),  -- NULL when no round wrote the row
  alias_of   integer,
  reason     text NOT NULL,
  round      integer,
  PRIMARY KEY (relay, at)
);

CREATE TABLE derived (                   -- one row per derived table: the checkpoint
  tbl      text PRIMARY KEY,
  done_ins integer NOT NULL,             -- last insert day done
  epoch    integer NOT NULL DEFAULT 1,   -- rebuild number, part of the insert tokens
  canon    integer NOT NULL DEFAULT 0,   -- relay map version the table was built with (data.md#canonical)
  canon_removed integer NOT NULL DEFAULT 0,  -- oldest map version of the rows kept for removed months; 0: none (statistics.md#rebuild)
  kept_months integer[] NOT NULL DEFAULT '{}',  -- months (YYYYMM) a monthly job keeps because their source was removed (statistics.md#month-kept)
  rolled   integer NOT NULL DEFAULT 0,   -- insert day up to which rows are rolled up (statistics.md#roll-up)
  state    text NOT NULL CHECK (state IN ('ok', 'rebuilding', 'failed')),
  updated  timestamptz NOT NULL
);

CREATE TABLE invariant_day (             -- the invariant checks of one closed insert day (data.md#write-chain)
  ins        integer,
  name       text,                       -- 'sightings_without_event', 'events_without_sighting'
  value      bigint NOT NULL,            -- rows that break it; 0: it holds
  checked_at timestamptz NOT NULL,
  ms         integer NOT NULL,           -- time the check took
  PRIMARY KEY (ins, name)
);

CREATE TABLE repeats (                   -- harm counters per record partition (data.md#compaction)
  tbl   text,                            -- 'events' | 'sightings' | 'transitions'
  part  integer,                         -- the partition value: YYYYMM, 0 or 1
  rows  bigint NOT NULL DEFAULT 0,       -- rows known to repeat a stored key; added in the epoch transaction
  pruned_at timestamptz,                 -- last prune action with lightweight deletes on the partition; NULL when none
  PRIMARY KEY (tbl, part)                -- rows and pruned_at are reset when the partition is compacted
);

CREATE TABLE migration_announce (        -- one row while a migration waits for the schema lock (deploy.md#upgrade)
  id      smallint PRIMARY KEY CHECK (id = 1),
  version text NOT NULL,                 -- the name of the last migration to apply, e.g. 'NNNN_relay_alias'
  at      timestamptz NOT NULL
);

CREATE TABLE part_snapshot (             -- active parts of the record tables at maintain's last daily snapshot
  tbl       text,
  partition text,                        -- partition id, as system.parts gives it
  min_block bigint,                      -- block range of the part
  max_block bigint NOT NULL,
  rows      bigint NOT NULL,
  at        timestamptz NOT NULL,
  PRIMARY KEY (tbl, partition, min_block)
);

CREATE TABLE backup_proof (              -- the last proof of each backed-up table partition (deploy.md#backup-verify)
  tbl       text,                        -- a ClickHouse table, or 'pg:<table>' for a PostgreSQL table
  partition text,                        -- partition id; '' for a table without partitions
  backup    text NOT NULL,               -- the backup whose manifest named the proven piece
  piece     text NOT NULL,               -- the newest piece of the chain that was restored
  cycle     integer NOT NULL,            -- the verify cycle of this proof
  proven_at timestamptz NOT NULL,
  result    text NOT NULL CHECK (result IN ('ok', 'fail')),
  detail    text,                        -- the failed step: restore, count, id, signature
  chain_bad boolean NOT NULL DEFAULT false,  -- set by a failed proof: the next backup starts a new base here
  PRIMARY KEY (tbl, partition)
);

CREATE TABLE level_raise (               -- a derived table to rebuild after a level raise of a kind from meta
  tbl        text,                       -- 'current' or 'deletion' (statistics.md#level-raise)
  kind       integer,
  raised     timestamptz NOT NULL,       -- the config_log time of the raise
  state      text NOT NULL CHECK (state IN ('waiting', 'rebuilding', 'done')),
  late       bigint NOT NULL DEFAULT 0,  -- richer rows of the kind written after the last rebuild (import, refetch)
  rebuilt_at timestamptz,
  PRIMARY KEY (tbl, kind)
);

CREATE TABLE alert_state (               -- one row per alert rule, written by maintain at each tick (flow.md#alerts)
  alert          text PRIMARY KEY,       -- the rule name, e.g. 'DiskLow'; the row 'heartbeat' holds the last heartbeat request
  severity       text NOT NULL CHECK (severity IN ('critical', 'warn')),
  state          text NOT NULL CHECK (state IN ('firing', 'resolved')),
  since          timestamptz,            -- start of the current or last firing
  value          text,                   -- the value that fired, as shown
  resolved_at    timestamptz,
  notified_at    timestamptz,            -- last delivery to notify_url (or last heartbeat request)
  notify_error   text                    -- last delivery error; NULL after a success
);
