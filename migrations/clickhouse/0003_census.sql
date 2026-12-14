-- online
-- The census record of v0.3: hosts, rounds, checks with every column and enum value of v0.5, the relay_state_log
-- copy, the derived relay_latest; the user census and its grants, and the one revoke of collect. The DDL is the one
-- of docs/spec/data.md (#relays, #census-tables, #census-derived), without the database name: migrate runs each
-- statement in the database of its engine URL. The v0.5 tables docs, certs, ip_info and alias_tests come later.
-- Each statement is safe to run again: a migrate that stopped half way runs the whole file again on its next start.

CREATE TABLE IF NOT EXISTS hosts (
  id      UInt32 CODEC(LZ4),
  name    String CODEC(LZ4),               -- lower case, IDN in punycode
  network Enum8('clearnet' = 1, 'tor' = 2, 'i2p' = 3, 'loki' = 4) CODEC(LZ4)
) ENGINE = ReplacingMergeTree ORDER BY id
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- Copy of the PostgreSQL relay_state_log: one row per change of state, health or round outcome
CREATE TABLE IF NOT EXISTS relay_state_log (
  relay      UInt32 CODEC(LZ4),
  at         DateTime64(3) CODEC(LZ4),
  from_state Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) CODEC(LZ4),
  to_state   Enum8('' = 0, 'active' = 1, 'dormant' = 2, 'alias' = 3, 'blocked' = 4) CODEC(LZ4),
  health     Enum8('' = 0, 'up' = 1, 'flaky' = 2, 'down' = 3, 'unknown' = 4) CODEC(LZ4), -- after the change
  round_outcome Enum8('' = 0, 'answered' = 1, 'limited' = 2, 'failed' = 3,
                      'refused' = 4, 'unknown' = 5) CODEC(LZ4), -- '' when no round wrote the row
  alias_of   UInt32 CODEC(LZ4),            -- 0 unless to_state = 'alias'
  reason     LowCardinality(String) CODEC(LZ4), -- closed list with round 0: docs/spec/data.md#relays
  round      UInt32 CODEC(LZ4)             -- 0 when not from a census round
) ENGINE = MergeTree ORDER BY (relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

CREATE TABLE IF NOT EXISTS rounds (
  round    UInt32 CODEC(LZ4),
  monitor  UInt16 CODEC(LZ4),                   -- vantage id of this census: 1 (one census per database)
  started  DateTime64(3) CODEC(LZ4),
  finished DateTime64(3) CODEC(LZ4),
  canary   Enum8('ok' = 1, 'fail' = 2) CODEC(LZ4),
  status   Enum8('ok' = 1, 'unknown' = 2) CODEC(LZ4), -- unknown: the canary failed; nothing is relay evidence
  subjects UInt32 CODEC(LZ4),
  families Enum8('' = 0, 'v4' = 4, 'v6' = 6, 'v4v6' = 10) CODEC(LZ4), -- address families whose canary passed
  vantage  LowCardinality(String) CODEC(LZ4),   -- 2-character geohash of the vantage; '' = unknown or turned off
  vantage_asn Nullable(UInt32) CODEC(LZ4)       -- AS number of the egress address (asn_database); never the address
) ENGINE = MergeTree ORDER BY round
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- One row per check per subject per round; v0.3 writes open, read and live, the other types are v0.5
CREATE TABLE IF NOT EXISTS checks (
  type   Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5,
               'dns' = 6, 'ssl' = 7, 'net' = 8, 'geo' = 9, 'stored' = 10, 'retained' = 11,
               'live' = 12) CODEC(LZ4),          -- live: written by collect only
  host   UInt32 CODEC(LZ4),                      -- always set
  relay  UInt32 CODEC(LZ4),                      -- 0 for host and address checks (dns, ssl, net, geo)
  at     DateTime64(3) CODEC(LZ4),               -- start of the check
  port   UInt16 CODEC(LZ4),                      -- ssl: the port of the handshake; 0 otherwise
  round  UInt32 CODEC(LZ4),                      -- 0 for a row of collect
  monitor UInt16 CODEC(LZ4),                     -- vantage id of this census
  method UInt8 CODEC(LZ4),                       -- census from 1 (census-v1 = 1), collect from 128 (collect-v1 = 128)
  status Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4) CODEC(LZ4),
  reason Enum8('' = 0, 'timeout' = 1, 'dns' = 2, 'port-closed' = 3, 'unreachable' = 4, 'tls' = 5,
               'http' = 6, 'protocol' = 7, 'auth-required' = 8, 'payment-required' = 9, 'pow' = 10,
               'restricted' = 11, 'blocked' = 12, 'rate-limited' = 13, 'invalid' = 14,
               'duplicate' = 15, 'error' = 16, 'disabled' = 17, 'not-applicable' = 18,
               'no-database' = 19, 'dependency' = 20, 'monitor' = 21, 'missing' = 22,
               'replaced' = 23, 'after-auth' = 24, 'blocked-address' = 25, 'mute' = 26,
               'unsupported' = 27) CODEC(LZ4), -- the closed list of census.md#check-result
  reason_text LowCardinality(String) CODEC(LZ4), -- raw text, URL and IP replaced, at most 200 chars
  http_status Nullable(UInt16) CODEC(LZ4),
  ms          Nullable(UInt32) CODEC(LZ4),       -- the time of the check; open: TCP connect start to upgrade (no DNS)
  dns_ms      Nullable(UInt32) CODEC(LZ4),       -- open: the phases; NULL when not reached or not used
  tcp_ms      Nullable(UInt32) CODEC(LZ4),
  tls_ms      Nullable(UInt32) CODEC(LZ4),
  upgrade_ms  Nullable(UInt32) CODEC(LZ4),
  family      Nullable(Enum8('v4' = 4, 'v6' = 6)) CODEC(LZ4),
  ip          Nullable(IPv6) CODEC(LZ4),         -- address used (v4 mapped)
  tcp_v4      Enum8('' = 0, 'ok' = 1, 'not-tried' = 2, 'timeout' = 3, 'port-closed' = 4,
                    'unreachable' = 5, 'monitor' = 6) CODEC(LZ4), -- open of the census: TCP outcome per family;
  tcp_v6      Enum8('' = 0, 'ok' = 1, 'not-tried' = 2, 'timeout' = 3, 'port-closed' = 4,
                    'unreachable' = 5, 'monitor' = 6) CODEC(LZ4), -- '' = no address of that family
  cdn         LowCardinality(String) CODEC(LZ4), -- open: provider when the address is in the CDN ranges; '' otherwise
  host_sockets UInt16 CODEC(LZ4),                -- open: sockets of this installation open to the host at the start
  retry_after LowCardinality(Nullable(String)) CODEC(LZ4), -- open, answer other than 101: kept headers, at most 64 chars
  cf_mitigated LowCardinality(Nullable(String)) CODEC(LZ4),
  via         LowCardinality(Nullable(String)) CODEC(LZ4),
  auth_challenge UInt8 CODEC(LZ4),               -- read: 1 when an AUTH challenge arrived
  events      Nullable(UInt32) CODEC(LZ4),       -- read: events before EOSE; live: EVENT messages in the bucket
  last_at     Nullable(DateTime64(3)) CODEC(LZ4), -- live: last message or pong of the bucket (at = the first)
  doc         Nullable(FixedString(32)) CODEC(LZ4), -- nip11: sha256 of the raw body -> docs
  doc_norm    Nullable(FixedString(32)) CODEC(LZ4), -- nip11: hash without volatile fields (change detection)
  server      LowCardinality(Nullable(String)) CODEC(LZ4), -- http, and open with an answer other than 101
  a           Array(IPv4) CODEC(LZ4),            -- dns, sorted
  aaaa        Array(IPv6) CODEC(LZ4),
  cname       Nullable(String) CODEC(LZ4),
  ns          Array(String) CODEC(LZ4),
  ptr         Nullable(String) CODEC(LZ4),
  cert        Nullable(FixedString(32)) CODEC(LZ4), -- ssl: fingerprint -> certs
  verify      Enum8('' = 0, 'ok' = 1, 'expired' = 2, 'not-yet-valid' = 3, 'hostname' = 4,
                    'untrusted' = 5, 'self-signed' = 6, 'incomplete-chain' = 7, 'revoked' = 8,
                    'error' = 9) CODEC(LZ4),
  tls_version LowCardinality(Nullable(String)) CODEC(LZ4),
  ip_edition  LowCardinality(Nullable(String)) CODEC(LZ4), -- net, geo: edition of the address database -> ip_info
  probe_event Nullable(FixedString(32)) CODEC(LZ4), -- write, stored, retained: id of the probe event
  probe_slot  Enum8('' = 0, 'h' = 1, 'd' = 2) CODEC(LZ4),
  probe_age_s Nullable(UInt32) CODEC(LZ4)        -- retained: age of the previous probe event
) ENGINE = MergeTree
PARTITION BY toYYYYMM(at)
ORDER BY (type, host, relay, at)
SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, storage_policy = 'record';

-- Latest check per relay (or host) and type, with the health word of the relay
CREATE TABLE IF NOT EXISTS relay_latest (
  host   UInt32,
  relay  UInt32,
  type   Enum8('open' = 1, 'read' = 2, 'write' = 3, 'nip11' = 4, 'http' = 5,
               'dns' = 6, 'ssl' = 7, 'net' = 8, 'geo' = 9, 'stored' = 10, 'retained' = 11),
  port   UInt16,                             -- as checks.port: the ssl port; 0 otherwise
  at     DateTime64(3),
  status Enum8('ok' = 1, 'fail' = 2, 'skip' = 3, 'unknown' = 4),
  reason LowCardinality(String),
  ms     Nullable(UInt32),
  doc    Nullable(FixedString(32)),
  cert   Nullable(FixedString(32)),          -- ssl: fingerprint -> certs
  health Enum8('' = 0, 'up' = 1, 'flaky' = 2, 'down' = 3, 'unknown' = 4)
) ENGINE = ReplacingMergeTree(at)
ORDER BY (relay, host, type, port)
SETTINGS storage_policy = 'derived';

-- The writer user of census (docs/spec/code.md#roles). Users are global and every test database migrates at once,
-- so the user is created only when missing and never altered here; the user step of migrate sets its password from
-- the secret file ch_census (docs/spec/deploy.md#secrets).
CREATE USER IF NOT EXISTS census IDENTIFIED WITH sha256_password BY {password:String};

-- census reads the database and inserts only into its own tables and the copies; never into events, sightings,
-- sessions, transitions or samples. Each grant names a table of this database only, never *.*.
GRANT SELECT ON * TO census;
GRANT INSERT ON rounds TO census;
GRANT INSERT ON checks TO census;
GRANT INSERT ON relay_latest TO census;
GRANT INSERT ON relays TO census;
GRANT INSERT ON hosts TO census;
GRANT INSERT ON relay_state_log TO census;

-- census is the one executor of relay state: collect keeps its database-wide grant of 0001_record.sql, checks
-- included, but never inserts a relay_state_log row (docs/spec/code.md#roles).
REVOKE INSERT ON relay_state_log FROM collect;
