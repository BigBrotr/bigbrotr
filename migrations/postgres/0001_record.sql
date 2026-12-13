-- online
-- The v0.1 coordination tables: host, relay, cursor, batch, job, and the sequence session_id. The DDL is the one of
-- docs/spec/data.md#postgresql. No role: the image creates the one role bigbrotr (docs/spec/code.md#isolation).

CREATE TABLE host (                      -- one row per host name; relay.host references it from the first migration
  id      integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  name    text NOT NULL UNIQUE,          -- lower case, IDN in punycode
  network text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki'))
);

CREATE TABLE relay (
  id                integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,  -- never reused
  url               text NOT NULL UNIQUE,      -- canonical URL with its path
  norm_version      smallint NOT NULL,
  host              integer REFERENCES host(id),   -- NULL for import pseudo relays
  network           text NOT NULL CHECK (network IN ('clearnet', 'tor', 'i2p', 'loki', 'import')),
  state             text NOT NULL CHECK (state IN ('active', 'dormant', 'alias', 'blocked')),
  health            text NOT NULL DEFAULT 'unknown' CHECK (health IN ('up', 'flaky', 'down', 'unknown')),
  state_at          timestamptz NOT NULL,
  alias_of          integer REFERENCES relay(id),  -- set only when state = 'alias'
  alias_method      text CHECK (alias_method IN ('live-v1', 'import', 'operator')),  -- import: an alias state an import brought; operator: bigbrotr relay alias
  alias_at          timestamptz,
  recheck_at        timestamptz,               -- next alias test or dormant check
  secret_path       boolean NOT NULL DEFAULT false,  -- never published
  discovered_at     timestamptz NOT NULL,
  discovered_source text NOT NULL,             -- seed | event | nip66 | directory:<name> | operator | import:<id>
  discovered_from   bytea,                     -- id of the first source event; NULL for seed, operator, directory
  last_mentioned_at timestamptz
);

CREATE TABLE cursor (
  relay  integer REFERENCES relay(id),
  stream text CHECK (stream IN ('live', 'history')),  -- one history subscription per relay
  pos    bigint,                         -- created_at reached (history) or receive time (live)
  pinned bigint,                         -- oldest receive time not yet acknowledged of a cold partition
  PRIMARY KEY (relay, stream)
);

CREATE TABLE batch (                     -- one row per acknowledged epoch: the history of W
  epoch    bigint PRIMARY KEY,
  writer   text NOT NULL,                -- collect | import:<id>
  w        timestamptz NOT NULL,         -- all rows of this writer up to w are written
  ins      integer NOT NULL,             -- insert day of the rows of this epoch
  rows     bigint NOT NULL,
  chain_ms integer NOT NULL
);

CREATE TABLE job (                      -- jobs and positions, e.g. 'discover:event', 'rebuild:relay_day', 'import:<id>'
  id         bigserial PRIMARY KEY,
  name       text NOT NULL,
  args       jsonb,
  state      text NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed')),
  started    timestamptz,
  ended      timestamptz,
  checkpoint jsonb
);

CREATE SEQUENCE session_id;              -- taken in blocks of 1,000 per process
