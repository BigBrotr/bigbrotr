-- online
-- The whole PostgreSQL schema (docs/spec/data.md#fold, docs/spec/data.md#postgresql): the registry, the
-- epochs and their journal, the jobs, the coordination and status rows, and the fence of the batch row. Until the tag
-- 1.0.0 a schema change edits this file in place: no second file, and no ALTER TABLE,
-- DROP or RENAME. migrate refuses a database that an earlier content of this file made, and it is built again.
-- The file and its ledger row commit in one transaction. It changes only objects of the search path, and takes no
-- advisory lock: step 3 of backup verify runs it again in a scratch schema of the live database
-- (docs/spec/data.md#migrations, "Search path only"). No role and no grant: the one role bigbrotr, which the image
-- makes, owns every object (docs/spec/code.md#isolation).

CREATE TABLE host (                      -- one row per host name; relay_url.host references it
  id      integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name    text NOT NULL UNIQUE,          -- lower case, IDN in punycode
  network text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki')),
  conns_full timestamptz               -- when all 60 new connections of the budget of the host are back, one each minute; NULL = none taken yet
);

CREATE TABLE relay_url (
  id                integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,  -- never reused
  url               text NOT NULL UNIQUE,      -- canonical URL with its path
  norm_version      smallint NOT NULL,
  host              integer REFERENCES host(id),   -- NULL for import pseudo relays
  network           text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki', 'import')),
  state             text NOT NULL CHECK (state IN ('active', 'dormant', 'alias', 'excluded')),
  health            text NOT NULL DEFAULT 'unknown' CHECK (health IN ('up', 'down', 'unknown')),  -- the word of the last judged round; a reader shows it until health_until
  evidence_at       timestamptz,               -- newest evidence that the census judged of the relay (census.md#health-word); NULL before the first
  health_until      timestamptz,               -- until when that evidence keeps the word of health; NULL: no word holds
  state_at          timestamptz NOT NULL,
  alias_of          integer REFERENCES relay_url(id),  -- set only when state = 'alias'
  alias_method      text CHECK (alias_method IN ('live-v1', 'import', 'operator')),  -- import: an alias state an import brought; operator: bigbrotr relay alias
  alias_at          timestamptz,
  recheck_at        timestamptz,               -- next alias test or dormant check
  secret_path       boolean NOT NULL DEFAULT false,  -- never published
  discovered_at     timestamptz NOT NULL,
  discovered_source text NOT NULL,             -- seed | event | nip66 | directory:<name> | operator | import:<id>
  discovered_from   bytea,                     -- id of the first source event; NULL for seed, operator, directory
  last_mentioned_at timestamptz,
  counts_as         text CHECK (counts_as IN ('relay', 'copy', 'not_known')), -- what the comparison with the others of its host and port says, relay also for one that is alone there; NULL: not compared yet
  counts_as_id      integer REFERENCES relay_url(id),  -- of a copy its relay, and of one not known the address that stands for its server
  CHECK (coalesce(counts_as IN ('copy', 'not_known'), false) = (counts_as_id IS NOT NULL))
);
CREATE INDEX relay_host ON relay_url (host);  -- each session, pause and new connection asks for the relays of one host: without it, a read of the whole registry

CREATE TABLE batch (                     -- one row per acknowledged epoch: the history of W
  epoch    bigint PRIMARY KEY,           -- the number that the writer took in open_epoch: the millisecond of the seal
  writer   text NOT NULL,                -- live | bulk (the lanes of collect) | import:<id>
  w        timestamptz NOT NULL,         -- all rows of this writer up to w are written
  insert_day integer NOT NULL,             -- insert day of the rows of this epoch
  rows     bigint NOT NULL,
  chain_ms integer NOT NULL
);
CREATE INDEX batch_w ON batch (writer, w);      -- for W of a lane, which each answer reads: without it, a read of every epoch since the start
CREATE INDEX batch_insert_day ON batch (writer, insert_day);  -- for the last insert day of a writer, which maintain reads to know whether a day is closed

CREATE TABLE open_epoch (                -- one row per epoch number that is taken and not acknowledged: the walk by arrival ends below the lowest
  epoch    bigint PRIMARY KEY,           -- the millisecond of the seal, or 1 above the highest number of batch and open_epoch when that is higher
  writer   text NOT NULL,                -- live | bulk (the lanes of collect) | import:<id>
  bodies   integer NOT NULL DEFAULT 0    -- of an import: how many bodies its block writes; open_body holds their keys
);
CREATE TABLE open_body (                 -- the bodies of each open block of an import, by their whole keys, written before the first of them is sent: nothing else names each of them once the writer has stopped; they go with the number
  epoch    bigint NOT NULL REFERENCES open_epoch (epoch) ON DELETE CASCADE,
  part     integer NOT NULL,             -- the place of the row among those of its block, from 0
  keys     bytea STORAGE EXTERNAL NOT NULL, -- at most 10,000 keys of 74 B: kind 2, pubkey 32, created_at 8, id 32; little-endian
  PRIMARY KEY (epoch, part)
);

CREATE TABLE keep_rule (                 -- one row, made by the first start from the file: what is stored, and what a person wants
  id         smallint PRIMARY KEY CHECK (id = 1),
  in_force   jsonb NOT NULL,             -- core::keep::Keep: what is stored now
  wish       jsonb,                      -- the one of the file when it takes something away: it waits whole for the yes. NULL: nothing waits
  wish_code  text,                       -- the code that says yes to exactly this wish
  floor      bigint NOT NULL DEFAULT 0 CHECK (floor >= 0), -- the oldest created_at that is kept, whatever the rule counts by. The worker alone raises it, once a night, so no clock of a writer decides; it only rises until a new rule
  text_floor bigint NOT NULL DEFAULT 0 CHECK (text_floor >= 0), -- the oldest created_at whose text is kept, in the same way
  next_month integer,                    -- with a size: the month that goes next, as a partition value, and since when a person was told
  said_at    timestamptz,
  CHECK ((wish IS NULL) = (wish_code IS NULL) AND (next_month IS NULL) = (said_at IS NULL))
);
CREATE TABLE removal (                   -- what a person removed. The row stays as long as it may not come back
  id         serial PRIMARY KEY,
  what       text NOT NULL CHECK (what IN ('pubkey', 'event', 'import')),
  target     bytea NOT NULL,             -- the 32 B of a pubkey; the key of an event, as in open_body; the two bytes of an import, little-endian
  asked_at   timestamptz NOT NULL DEFAULT now(),
  epoch      bigint NOT NULL,            -- the highest number of open_epoch and batch when it was asked: what is on its way is at or below it
  rules      bigint NOT NULL,            -- rules_version from which on nothing is judged by what goes; of an import it is set again once its copies are gone
  deletes_at timestamptz,                -- of an import: since when its events go. From here to done_at the tray keeps its days
  done_at    timestamptz,                -- NULL: it goes on
  allowed_at timestamptz,                -- a person took it back: the events may come in again
  CHECK (length(target) = CASE what WHEN 'pubkey' THEN 32 WHEN 'event' THEN 74 ELSE 2 END)
);
CREATE UNIQUE INDEX removal_once ON removal (what, target) WHERE allowed_at IS NULL;
CREATE TABLE rules_version (             -- one row: a number that rises with each change of keep_rule, of removal and of not_read. A writer takes its number of open_epoch first and reads this one then, so it sees the rule or the rule sees its number
  id      smallint PRIMARY KEY CHECK (id = 1),
  version bigint NOT NULL
);
INSERT INTO rules_version (id, version) VALUES (1, 0);
CREATE TABLE collect_start (             -- one row, written by each start of collect before it judges an event
  id    smallint PRIMARY KEY CHECK (id = 1),
  at    timestamptz NOT NULL,
  epoch bigint NOT NULL,                 -- the highest number then: what is open at or below it is of an older process
  rules bigint NOT NULL                  -- rules_version then
);

CREATE TABLE job (                      -- jobs and positions, e.g. 'discover:event', 'rebuild:relay_day', 'import:<id>'
  id         bigserial PRIMARY KEY,
  name       text NOT NULL,
  args       jsonb,
  state      text NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed', 'refused')),  -- refused: it did not start, and wrote nothing
  started    timestamptz,
  ended      timestamptz,
  checkpoint jsonb
);
CREATE UNIQUE INDEX job_queued ON job (name) WHERE state = 'queued';  -- one queued row per name

CREATE SEQUENCE import_id MAXVALUE 65535; -- imports.id and the import_id of its copies; never reused
CREATE SEQUENCE rank_run;                -- rank_runs.run, one per ranking computation; never reused (v0.10)

CREATE TABLE governor (                  -- one row, upserted every 10 s by collect
  id         smallint PRIMARY KEY CHECK (id = 1),
  at         timestamptz NOT NULL,
  history    text NOT NULL CHECK (history IN ('goes', 'disk', 'parts', 'size', 'traffic', 'engine')), -- it goes, or what it waits for
  history_since timestamptz NOT NULL,
  live       text NOT NULL CHECK (live IN ('reading', 'closed')),
  bulk       text NOT NULL CHECK (bulk IN ('may_start', 'days', 'pause', 'stop')),
  guard      text NOT NULL CHECK (guard IN ('none', 'history', 'collection')),  -- disk guard
  parts      bigint,                     -- the most active parts of one partition; NULL: ClickHouse did not answer
  rejected   bigint NOT NULL,            -- inserts that ClickHouse refused since its start
  disk_free  bigint NOT NULL,
  stages     jsonb NOT NULL              -- the stage summary of status collect
);

CREATE TABLE path_pace (                 -- at most one row, written by the census after each probe, and when dials pass again; no row: the pace of the new connections is the key (collect.md#learned-pace)
  id       smallint PRIMARY KEY CHECK (id = 1),
  at       timestamptz NOT NULL,         -- when it was written: 24 h later the row counts for nothing
  broken   text CHECK (broken IN ('all', 'v4')), -- the last probe reached nothing, over both families or over IPv4 alone, and the dials since fail; NULL: it works
  pace     integer CHECK (pace > 0),     -- new connections a second of the whole host, under the key; NULL: the key
  broke    integer CHECK (broke > 0),    -- the pace that broke the path last: for 24 h pace stays at half of it or less
  broke_at timestamptz,
  holds    integer,                      -- the live sockets of collect while the path took no new connection at 1 a second; NULL: it takes them
  CHECK ((pace IS NULL) = (broke IS NULL) AND (pace IS NULL) = (broke_at IS NULL))
);

CREATE TABLE relay_status (              -- one row per relay, upserted at the 10 s tick when values change
  relay_url_id   integer PRIMARY KEY REFERENCES relay_url(id),
  at             timestamptz NOT NULL,
  socket         text NOT NULL,          -- socket state of collect.md
  probed_at      timestamptz,
  auth_required  boolean,                -- the relay refused an anonymous read
  refused_until  timestamptz,            -- end of the host pause, written into every relay_url row of the host (collect.md#backoff)
  refused_wait   integer,                -- current pause in seconds; doubles at each refusal in a row, up to 6 h
  refused_daily  boolean NOT NULL DEFAULT false,  -- the pause is the 24 h one of HTTP 403 alone (collect.md#backoff, rule 7), not one that the relay asked for
  refused_since  timestamptz,            -- first refused round of the current run of refusals; NULL after an answer or a failure
  outcome        text CHECK (outcome IN ('answered', 'failed', 'refused')),  -- last new connection, any role; a status counter (the census evidence is the checks rows)
  outcome_reason text,                   -- check reason of census.md#check-result, or the refused answer
  outcome_at     timestamptz,
  failed_run     smallint NOT NULL DEFAULT 0,  -- failed new connections in a row; a counter for status only (the census reads the checks rows)
  conns_full     timestamptz,            -- when all 12 new connections of the budget of the relay are back, one each 5 min; NIP-11 GETs, all roles and the CLI count (collect.md#limits)
  day            date,                   -- the UTC day of the counters below
  conns_day      integer NOT NULL DEFAULT 0,   -- new connection attempts of all roles and the CLI that day, refused and failed ones included
  requests_day   integer NOT NULL DEFAULT 0,   -- REQ, COUNT, NEG-OPEN, requests by ids, all roles
  refusals_day   jsonb,                  -- refusals by answer: the HTTP status, rate-limited, blocked, notice_rate, notice_limit, notice_slow
  history_filter text CHECK (history_filter IN ('kept', 'known', 'public', 'all')),  -- the kinds of the history requests that the relay took at its last probe (collect.md#class); NULL = not probed
  attempts       integer NOT NULL,
  next_attempt   timestamptz,
  last_error     text,
  live_rate      real,                   -- events/s
  live_event_at  timestamptz,            -- last event received on the live socket; a counter for status (the census evidence is the live rows of checks)
  live_filter    text CHECK (live_filter IN ('kept', 'known', 'public', 'all')),  -- the kinds of the last live subscription that the relay took (collect.md#live-filter); NULL = none yet
  bucket         real,                   -- live token bucket level
  read_pause_ms  bigint,
  history_bytes  bigint,                 -- the bytes of its history that no epoch confirmed yet
  served_today   bigint,                 -- bytes served today (history and audit)
  cold_bytes     bigint,
  invalid        jsonb,                  -- counts by reject reason today
  silence_closes integer,
  seen_on_no_other real,                 -- share of the bodies that live made new and that no other relay gave, last 24 h
  no_live        text CHECK (no_live IN ('live_budget', 'address_cap', 'traffic_limit', 'auth_required', 'blocked')),  -- why no live connection is kept, by rule: a limit (collect.md#relays, rule 3), or what the relay refuses until a probe says otherwise (collect.md#no-live); NULL when neither holds it
  history        text CHECK (history IN ('asking', 'done', 'refused_age', 'refused_auth', 'refused_size', 'depth_limit', 'not_asked'))   -- whether history goes on (collect.md#history-asks); NULL = not looked at yet, or collect does not read the relay now
);

CREATE TABLE relay_standing (            -- how each relay stood after its last check, written by collect at its 10 s tick
  relay_url_id integer PRIMARY KEY REFERENCES relay_url(id),
  state        text NOT NULL CHECK (state IN ('online', 'auth_required', 'refuses', 'error', 'no_answer', 'not_checked')),
  since        timestamptz NOT NULL,
  until        timestamptz NOT NULL,     -- from here on not_checked, when no other check came
  answered_at  timestamptz,              -- its last answer; NULL: it never gave one
  next_at      timestamptz NOT NULL,     -- when to look again
  failing       text CHECK (failing IN ('silent', 'error')), -- the failures in a row since that answer; NULL: none
  failing_since timestamptz,
  failing_until timestamptz,             -- from here on they are forgotten, when no other check came
  doubt         double precision,        -- the chance that the silences are the fault of our own line
  CHECK (num_nulls(failing, failing_since, failing_until, doubt) IN (0, 4))
);

CREATE TABLE relay_fact (                -- what stays for days at each relay, as it was last seen; asked once a day
  relay_url_id integer NOT NULL REFERENCES relay_url(id),
  name         text NOT NULL CHECK (name IN ('document', 'certificate', 'addresses', 'network', 'country', 'server')),
  value        jsonb NOT NULL,           -- the keys of each name are in core/src/relay_fact.rs
  since        timestamptz NOT NULL,     -- since when it has this value
  seen_at      timestamptz NOT NULL,     -- when it was last seen so
  PRIMARY KEY (relay_url_id, name)
);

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

CREATE TABLE alias_journal (             -- the rows of the alias tests that ClickHouse does not hold yet: the transaction of a verdict writes them, the census epoch of the next round sends them and deletes them (census.md#alias-journal)
  id   bigserial PRIMARY KEY,            -- in the order of the commits: the session of the census lock alone writes here
  test jsonb NOT NULL                    -- a row of alias_tests, by column
);

CREATE TABLE named_url (                 -- the addresses that somebody named and that never answered as a relay; an answer makes a relay_url row of one
  url           text PRIMARY KEY,          -- canonical URL
  host          text NOT NULL,
  port          integer NOT NULL,
  network       text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki')),
  named_at      timestamptz NOT NULL,      -- the first time
  named_in      text NOT NULL CHECK (named_in IN ('relay_list', 'monitor', 'tag', 'seed', 'import', 'person')),
  named_by      bytea,                     -- the event that named it first
  failing_since timestamptz,               -- its door opened, and it gave no answer of a relay; NULL: it was not asked yet
  reason        text,                      -- what it gave last
  next_at       timestamptz NOT NULL       -- when to ask it again, once its door opens
);
CREATE INDEX named_url_door ON named_url (host, port);

CREATE TABLE door (                      -- a host and port that did not open (no such name, no connection, no TLS): all its addresses wait together
  host    text NOT NULL,
  port    integer NOT NULL,
  since   timestamptz NOT NULL,
  reason  text NOT NULL,
  next_at timestamptz NOT NULL,
  PRIMARY KEY (host, port)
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

CREATE TABLE candidate_day (             -- the URLs found to be no relay: how many each UTC day, and why
  day     date NOT NULL,                       -- of the last attempt
  network text NOT NULL,
  reason  text NOT NULL,                       -- candidate.last_reason of that attempt
  urls    integer NOT NULL,                    -- the candidates that it made 'expired'
  PRIMARY KEY (day, network, reason)
);

CREATE TABLE relay_state_log (           -- every change of state, health or round outcome
  relay_url_id integer REFERENCES relay_url(id),
  at         timestamptz NOT NULL,
  from_state text,
  to_state   text NOT NULL,
  health     text,
  round_outcome text CHECK (round_outcome IN ('answered', 'limited', 'failed', 'refused', 'unknown')),  -- NULL when no round wrote the row
  alias_of   integer,
  reason     text NOT NULL,
  round      integer,
  copied     boolean NOT NULL DEFAULT false,   -- v0.3: the census copied the row to ClickHouse (census.md#registry-writes)
  PRIMARY KEY (relay_url_id, at)
);

CREATE TABLE derived (                   -- one row per derived table: the checkpoint
  tbl      text PRIMARY KEY,
  done_insert_day integer NOT NULL,      -- last insert day done
  epoch    integer NOT NULL DEFAULT 1,   -- rebuild number; a run of a whole table reads it before and after (statistics.md#monthly-whole)
  map_version integer NOT NULL DEFAULT 0, -- relay map version the table was built with (data.md#canonical)
  oldest_map_version integer,            -- oldest map version of the rows that a rebuild kept for removed months; NULL: none (statistics.md#rebuild)
  kept_months integer[] NOT NULL DEFAULT '{}',  -- months (YYYYMM) a monthly job keeps because their source was removed (statistics.md#month-kept)
  moved_months integer[] NOT NULL DEFAULT '{}', -- months (YYYYMM) of a monthly table that still count by an older map than map_version (statistics.md#moved)
  rolled   integer NOT NULL DEFAULT 0,   -- insert day up to which rows are rolled up (statistics.md#roll-up); of by_arrival, up to which they are gone (data.md#arrival-window)
  state    text NOT NULL CHECK (state IN ('ok', 'rebuilding', 'failed')),
  since    timestamptz,                  -- since when state is not 'ok', over every try; NULL while it is
  updated  timestamptz NOT NULL
);

CREATE TABLE invariant_day (             -- the invariant checks of one closed insert day (data.md#write-chain)
  insert_day integer,
  name       text,                       -- 'copies_without_event', 'events_without_copy'
  value      bigint NOT NULL,            -- rows that break it; 0: it holds
  checked_at timestamptz NOT NULL,
  ms         integer NOT NULL,           -- time of the pass that counted it, per day of the pass
  PRIMARY KEY (insert_day, name)
);

CREATE TABLE repeats (                   -- harm counters per record partition (data.md#compaction)
  tbl   text,                            -- 'events' | 'copy_changes'
  part  integer,                         -- the partition value: YYYYMM, 0 or 1
  rows  bigint NOT NULL DEFAULT 0,       -- rows known to repeat a stored key; added in the epoch transaction
  pruned_at timestamptz,                 -- last prune action whose space returns with a rewrite of the partition; NULL when none
  compacted_at timestamptz,              -- end of the last compaction of the partition, for the base of the backup; NULL when none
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
  detail    text,                        -- the failed step: file, restore, count, checksum, id, signature
  chain_bad boolean NOT NULL DEFAULT false,  -- set by a failed proof: the next backup starts a new base here
  record_bad boolean NOT NULL DEFAULT false, -- set in its place when the partition of the record is damaged too: a new
                                         -- copy would be damaged as this one
  ok_backup text,                        -- the newest backup on which a proof passed; null before one, and once the
                                         -- piece that passed fails
  restored    text,                      -- which files were restored by which engine (deploy.md#proof-ways); null before
                                         -- a proof that passed by a restore, and after a failed one
  restored_at timestamptz,               -- when
  PRIMARY KEY (tbl, partition)
);

CREATE TABLE richer_rows (               -- the stored events of a kind that got a richer row (statistics.md#richer-rows)
  kind integer PRIMARY KEY,
  rows bigint NOT NULL                   -- from an import or a live copy, since the installation began
);

CREATE TABLE own_events (                -- events this installation signs for the network, exact bytes
  publication text NOT NULL CHECK (publication IN ('nip66', 'nip85')),  -- the publication that signed it: its relays and its rests (nip66.md#own-events)
  pubkey     bytea NOT NULL,             -- the signing key: identity or key_file (NIP-66), a service key (NIP-85)
  addr       text NOT NULL,              -- 'kind:d' of the address; a NIP-85 kind 5 holds the address it deletes
  id         bytea NOT NULL UNIQUE,      -- event id
  kind       integer NOT NULL,
  created_at bigint NOT NULL,            -- a 30166 is removed 3 × frequency after it (nip66.md#rules); no other row expires but those of an ended NIP-85 view (nip85.md#signing)
  event      bytea NOT NULL,             -- the exact signed JSON; a retry and a REQ send the same bytes
  send_until timestamptz,                -- a 30166: 3 hours after it, then no send is tried any more; NULL: no limit
  PRIMARY KEY (pubkey, addr)             -- one event per signing key and address: a newer one replaces it
);

-- The events of a key in the order of a NIP-01 answer: a floor set of 82,000 leaves in pages, each one range of it.
CREATE INDEX own_events_newest ON own_events (pubkey, (-created_at), id);

CREATE TABLE own_event_send (            -- one row per (event, listed relay)
  event       bytea REFERENCES own_events(id) ON DELETE CASCADE,
  relay_url   text NOT NULL,
  sent_at     timestamptz,
  answer      text,                      -- last OK or CLOSED answer, or 'timeout'
  attempts    smallint NOT NULL DEFAULT 0,
  next_try_at timestamptz,               -- tries at 1, 5 and 30 min, then every 30 min
  publication text NOT NULL,             -- those of the event: the sends of a publication go newest first
  created_at  bigint NOT NULL,
  PRIMARY KEY (event, relay_url)
);

-- The due sends in the order they go: a first push of NIP-85 leaves about 82,000 open for each relay.
CREATE INDEX own_event_send_open ON own_event_send (relay_url, publication, created_at DESC, event)
  WHERE sent_at IS NULL;

CREATE TABLE alert_state (               -- one row per alert rule, written by maintain (flow.md#alerts)
  alert          text PRIMARY KEY,       -- the rule name, e.g. 'DiskLow'; the row 'heartbeat' holds the last heartbeat request
  severity       text NOT NULL CHECK (severity IN ('critical', 'warn')),
  state          text NOT NULL CHECK (state IN ('firing', 'resolved')),
  since          timestamptz,            -- start of the current or last firing
  value          text,                   -- the value that fired, as shown
  resolved_at    timestamptz,
  notified_at    timestamptz,            -- last delivery to notify_url (or last heartbeat request)
  notify_error   text,                   -- last delivery error; NULL after a success
  last_count     bigint                  -- the counter that the rule compared last: for InsertRejected the column rejected of governor; else NULL
);

CREATE TABLE status_hour (               -- v0.3: what maintain saw at its first tick of each UTC hour that ClickHouse answered (flow.md#hours)
  hour      integer PRIMARY KEY,         -- hours since 1970-01-01, UTC
  at        timestamptz NOT NULL,        -- the time of that tick
  tables    bigint NOT NULL,             -- bytes on disk of the active parts of every table, record and derived
  disk_free bigint,                      -- free bytes of the volume; NULL with no new row of governor
  memory    bigint,                      -- bytes of memory that collect uses; NULL while it does not run
  events    bigint,                      -- the events that collect has written since its first start (seen); NULL before the first
  delay_ms  bigint                       -- from the receipt of a live event to its acknowledged row, p95 of the slowest minute of the hour; NULL with no live event in it
);

CREATE TABLE chain_token (               -- v0.2: one row, written once by migrate (id 1, ON CONFLICT DO NOTHING) and never changed: the end of every chain query id of collect (#writer-stopped)
  id       smallint PRIMARY KEY CHECK (id = 1),
  token    uuid NOT NULL DEFAULT gen_random_uuid()  -- 122 random bits of the engine; no ClickHouse user but collect can read it; never printed, logged or served
);

INSERT INTO chain_token (id) VALUES (1) ON CONFLICT DO NOTHING;

CREATE TABLE installation (              -- one row, written by migrate: the id of this record, by which a backup target names the installation that writes to it (deploy.md#target-owner)
  one      boolean PRIMARY KEY DEFAULT true CHECK (one),
  id       uuid NOT NULL DEFAULT gen_random_uuid()  -- no secret: it opens nothing; a restore writes a new one
);

INSERT INTO installation (one) VALUES (true) ON CONFLICT DO NOTHING;

CREATE TABLE epoch_journal (             -- v0.2: the epochs of collect whose bodies are written and that are not acknowledged (flow.md#epoch), in rows of at most 5,000 entries; one transaction writes all rows of an epoch and one deletes them; collect only: an import (v0.4) writes none
  epoch    bigint NOT NULL,              -- the number of the epoch; a retry writes the rows again; a writer numbers its next epoch above every batch and journal row
  part     integer NOT NULL DEFAULT 0,   -- the place of the row among those of its epoch, from 0
  parts    integer NOT NULL DEFAULT 1,   -- how many rows the epoch has: a reader takes no part of it for the whole
  insert_day integer NOT NULL,             -- insert day of the epoch
  n        integer NOT NULL,             -- entries in rows
  rows     bytea NOT NULL,                -- n entries of 89 B, one for each relay where a body of the epoch appeared: kind 2, pubkey 32, created_at 8, id 32 (the events key), relay 4, method 1, access 1, noticed_at 8 (ms), level 1 (the stored number at which the body arrives, 0 when the store held it before the epoch: api.md#arrival); little-endian
  PRIMARY KEY (epoch, part)
);

CREATE TABLE live_journal (              -- each epoch of live from its seal until a sync has put it on the disk of ClickHouse, whole (flow.md#one-sync); empty where ClickHouse syncs each insert, and after a clean stop
  epoch    bigint NOT NULL,              -- the number of the epoch
  part     integer NOT NULL,             -- the place of the row among those of its epoch, from 0
  parts    integer NOT NULL,             -- how many rows the epoch has
  insert_day integer NOT NULL,             -- its insert day, which stays open for the day job while the row is there
  acked    boolean NOT NULL DEFAULT false,  -- the epoch has its batch row
  whole    bytea STORAGE EXTERNAL NOT NULL,  -- a cut of at most 1 MB of the epoch: its rows of each table, as JSON in one zstd frame
  PRIMARY KEY (epoch, part)
);

CREATE TABLE collect_fence (             -- v0.3: one row, written by migrate (id 1, ON CONFLICT DO NOTHING); the first take of the collect lock by each writer, and a prune that removes events before it reads the collect lock, replace the token (collect.md#collect-fence)
  id       smallint PRIMARY KEY CHECK (id = 1),
  token    uuid NOT NULL DEFAULT gen_random_uuid()  -- no secret: it opens nothing; a writer of collect that takes its lock again and finds another token exits 1
);

INSERT INTO collect_fence (id) VALUES (1) ON CONFLICT DO NOTHING;

CREATE TABLE collect_stop (              -- v0.3: one row, written by migrate (id 1, ON CONFLICT DO NOTHING); the clean-stop mark that the day closure reads (statistics.md#clean-stop)
  id       smallint PRIMARY KEY CHECK (id = 1),
  clean    boolean NOT NULL DEFAULT false   -- true only after a clean stop: the chain of collect sets it when it ends normally; the first take of the collect lock by a writer clears it
);

INSERT INTO collect_stop (id) VALUES (1) ON CONFLICT DO NOTHING;

CREATE TABLE seen (                      -- v0.3: one row for each lane, made by its first epoch transaction and added to by each one (migrate writes none): what collect has written since its first start; an import is not in it
  lane          text PRIMARY KEY CHECK (lane IN ('live', 'bulk')),
  events        bigint NOT NULL,         -- new bodies: an id that the record held before the epoch is not one
  relays        integer[] NOT NULL,      -- the relays that gave a copy, each once
  since         timestamptz NOT NULL,    -- the seal of the first epoch
  insert_day    integer NOT NULL,        -- the insert day of the newest epoch, a day number as insert_day of the record
  events_of_day bigint NOT NULL,         -- the new bodies of that day
  events_before bigint NOT NULL          -- and of the day before it
);

CREATE TABLE role_status (               -- v0.3: one row per role but collect, upserted at each 10 s tick of the role; the status row of collect is governor (flow.md#status)
  role   text PRIMARY KEY CHECK (role IN ('census', 'serve', 'maintain')),
  at     timestamptz NOT NULL,           -- the heartbeat: the time of the last tick of the role
  state  text NOT NULL CHECK (state IN ('running', 'idle', 'stopped')),  -- never 'stale': a reader judges that from at
  since  timestamptz NOT NULL,           -- the start of this run of the role: since_ms of api.md#res-status
  fields jsonb NOT NULL CHECK (jsonb_typeof(fields) = 'object')  -- the fields of the role in bigbrotr.status/1 (api.md#res-status) but state, since_ms and heartbeat_age_s: that document versions them; and config_loaded, the hash of what the role runs (config.md#reload)
);

CREATE TABLE role_start (                -- one row per role that ever started after a run with no clean stop (flow.md#alerts, RoleDown)
  role    text PRIMARY KEY CHECK (role IN ('collect', 'census', 'serve', 'maintain')),
  unclean timestamptz[] NOT NULL         -- those starts, the oldest first: the newest one and those of the 10 min before it
);

CREATE TABLE statement_wait (            -- one row per role that ever waited for ClickHouse to take a statement (flow.md#alerts, ClickHouseBusy); written each 10 s of a wait
  role  text PRIMARY KEY CHECK (role IN ('collect', 'census', 'serve', 'maintain')),
  since timestamptz NOT NULL,            -- since when the oldest statement that ClickHouse refuses waits
  at    timestamptz NOT NULL             -- when the role last said so: a row older than 30 s is of a wait that is over
);

-- Only the rows that the census has not copied to ClickHouse yet, so the read of each round stays small
-- (docs/spec/census.md#registry-writes).
CREATE INDEX relay_state_log_not_copied ON relay_state_log (relay_url_id, at) WHERE NOT copied;

-- The fence of the batch row (docs/spec/deploy.md#upgrade, "Two versions never write at the same time"): an epoch
-- transaction writes its batch row only while no session holds the schema lock in exclusive mode. The trigger takes
-- the schema lock ("bbschema", 0x6262736368656d61) in shared mode for its transaction, with no wait, before the row;
-- while a migrate holds it in exclusive mode the row is refused (55P03), so the epoch is not acknowledged and is sent
-- again. A transaction that wrote the row holds the shared mode to its end, so a migrate takes the lock only after it
-- (#1898).
CREATE FUNCTION batch_fence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT pg_try_advisory_xact_lock_shared(7089355634225016161) THEN
    RAISE EXCEPTION 'batch row refused: another session holds the schema lock in exclusive mode (a migrate applies)'
      USING ERRCODE = 'lock_not_available';
  END IF;
  RETURN NEW;
END
$$;

CREATE TRIGGER batch_fence BEFORE INSERT ON batch FOR EACH ROW EXECUTE FUNCTION batch_fence();
