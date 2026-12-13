-- online
-- The v0.2 coordination tables of collect: wanted, marked_day, governor and relay_status. The DDL is the one of
-- docs/spec/data.md#postgresql. No role and no grant: the one role bigbrotr owns them (docs/spec/code.md#isolation).
-- sessions.remote_ids (v0.2) needs no ClickHouse file: the v0.1 file already holds the column.

CREATE TABLE wanted (                    -- NIP-77 ids announced without a body
  id       bytea,
  relay    integer REFERENCES relay(id),
  at       timestamptz NOT NULL,
  attempts smallint NOT NULL DEFAULT 0,
  PRIMARY KEY (id, relay)
);

CREATE TABLE marked_day (                -- an insert day whose locator rows were skipped or may be lost
  tbl   text,
  ins   integer,
  since timestamptz NOT NULL,
  PRIMARY KEY (tbl, ins)
);

CREATE TABLE governor (                  -- one row, upserted every 10 s by collect
  id         smallint PRIMARY KEY CHECK (id = 1),
  at         timestamptz NOT NULL,
  credit     bigint NOT NULL,            -- history credit, bytes
  cap        bigint NOT NULL,
  epoch_ms   integer NOT NULL,
  live       text NOT NULL CHECK (live IN ('reading', 'sole_closed', 'closed')),
  bulk       text NOT NULL CHECK (bulk IN ('may_start', 'pause', 'stop')),
  guard      text NOT NULL CHECK (guard IN ('none', 'history', 'collection')),  -- disk guard (flow.md#disk)
  p          real, m real, l real,       -- the governor signals of flow.md
  delayed    bigint NOT NULL,            -- engine DelayedInserts, last value
  rejected   bigint NOT NULL,            -- engine RejectedInserts, last value
  disk_free  bigint NOT NULL,
  wanted     bigint NOT NULL,
  reason     text NOT NULL,              -- reason of the last change
  stages     jsonb NOT NULL              -- the stage summary of status --stages
);

CREATE TABLE relay_status (              -- one row per relay, upserted at the 10 s tick when values change
  relay          integer PRIMARY KEY REFERENCES relay(id),
  at             timestamptz NOT NULL,
  socket         text NOT NULL,          -- socket state of collect.md
  class          text CHECK (class IN ('nip77', 'paged', 'live')),  -- history class from the probe; NULL = not probed
  probed_at      timestamptz,
  page           integer,                -- page size: at most 500, measured by the probe and the walk (collect.md#class); never from NIP-11 before v0.5
  depth_limit    bigint,                 -- created_at top of the deepest window the relay refuses (collect.md#spot-checks); NULL = none; a probe clears it
  auth_required  boolean,                -- the relay refused an anonymous read
  refused_until  timestamptz,            -- end of the host pause, written into every relay row of the host (collect.md#backoff)
  refused_wait   integer,                -- current pause in seconds; doubles at each refusal in a row, up to 6 h
  refused_since  timestamptz,            -- first refused round of the current run of refusals; NULL after an answer or a failure
  outcome        text CHECK (outcome IN ('answered', 'failed', 'refused')),  -- last new connection, any role; a status counter (the census evidence is the checks rows)
  outcome_reason text,                   -- check reason of census.md#check-result, or the refused answer
  outcome_at     timestamptz,
  failed_run     smallint NOT NULL DEFAULT 0,  -- failed new connections in a row; a counter for status only (the census reads the checks rows)
  hour_start     timestamptz,            -- start of the current hour of the connection budget
  conns_hour     smallint NOT NULL DEFAULT 0,  -- new connections and NIP-11 GETs of all roles and the CLI in that hour; per host: the sum over its relays
  day            date,                   -- the UTC day of the counters below
  conns_day      integer NOT NULL DEFAULT 0,   -- new connection attempts of all roles and the CLI that day, refused and failed ones included
  requests_day   integer NOT NULL DEFAULT 0,   -- REQ, COUNT, NEG-OPEN, requests by ids, all roles
  refusals_day   jsonb,                  -- refusals by answer: 429, 403, 503, rate-limited, notice
  refused_after_success integer NOT NULL DEFAULT 0,  -- refused connections with a success in the last 24 h
  spot_checks_day jsonb,                 -- spot checks by claim and result (collect.md#spot-checks)
  broad_filters_refused boolean,         -- the probe flag of collect.md#class; NULL = not probed
  attempts       integer NOT NULL,
  next_attempt   timestamptz,
  last_error     text,
  live_rate      real,                   -- events/s
  live_event_at  timestamptz,            -- last event received on the live socket; a counter for status (the census evidence is the live rows of checks)
  bucket         real,                   -- live token bucket level
  read_pause_ms  bigint,
  credit_bytes   bigint,                 -- history credit in flight
  served_today   bigint,                 -- bytes served today (history and audit)
  cold_bytes     bigint,
  pinned         bigint,                 -- oldest receive time not acknowledged of a cold partition
  wanted         integer,
  invalid        jsonb,                  -- counts by reject reason today
  silence_closes integer,
  sole_source    real                    -- share of new events that only this relay gave, last 24 h
);
