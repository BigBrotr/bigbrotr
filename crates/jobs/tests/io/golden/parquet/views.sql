-- The bb.* views of BigBrotr over the files of this folder, for DuckDB. The paths are relative: start DuckDB in the
-- folder that holds this file.
--   duckdb -init views.sql
--   SELECT kind, count(*) AS events FROM bb.event GROUP BY kind ORDER BY events DESC;
-- SCHEMA.md says what each column is, MANIFEST.json what the folder holds. A view of SCHEMA.md that is not in this file
-- needs what no file of the folder has: the state of the instance, its removals or its URL rules.
CREATE SCHEMA IF NOT EXISTS bb;

-- One row per event id. content is NULL unless level = 'full'. Here and in bb.sighting each column names its table:
-- DuckDB 2.0.1 refuses a macro with a parameter id over a view that names a column id alone.
CREATE OR REPLACE VIEW bb.event AS
SELECT e.id, e.pubkey, e.kind, e.created_at, e.tags, e.content, CASE WHEN e.level <> 'meta' THEN e.sig END AS sig,
       e.level, e.content_bytes, e.insert_day, e.deletion_requested, e.expired, e.vanish_requested
FROM read_parquet('events/**/*.parquet', hive_partitioning = false) AS e;

-- One row per event, canonical relay, method, access and import run.
CREATE OR REPLACE VIEW bb.sighting AS
SELECT s.id, s.created_at, any_value(s.kind) AS kind, s.relay, s.method, s.access, s.import_id,
       min(s.first_seen) AS first_seen, min(s.insert_day) AS insert_day
FROM read_parquet('sightings/**/*.parquet', hive_partitioning = false) AS s
GROUP BY s.id, s.created_at, s.relay, s.method, s.access, s.import_id;

-- One row per relay URL, with its state at the cut of the folder.
CREATE OR REPLACE VIEW bb.relay AS
SELECT relay_id, url, relay, network, state, state_reason, health, round_outcome, alias_of, discovered_at,
       discovered_source, software, version
FROM read_parquet('relays/*.parquet');

-- One row per closed session: what was asked of which URL, over which window, and how it ended.
CREATE OR REPLACE VIEW bb.session AS
SELECT * FROM read_parquet('sessions/*.parquet');

-- One row per event that an audit found gone from inside the retained range of a relay, or back on it.
CREATE OR REPLACE VIEW bb.transition AS
SELECT id, created_at, relay, change, observed_at, session FROM read_parquet('transitions/*.parquet');

-- One row per audit session that found a horizon of a relay.
CREATE OR REPLACE VIEW bb.retention AS
SELECT relay, access, observed_at, session, t_from, t_min, gone_events FROM read_parquet('retention/*.parquet');

-- One row per event id that a spot check asked a relay again.
CREATE OR REPLACE VIEW bb.spot_check AS
SELECT id, created_at, kind, relay, session, claim, outcome, asked_at, insert_day
FROM read_parquet('samples/*.parquet');

-- The latest check of each type per canonical relay up to the cut, the checks of its host included.
CREATE OR REPLACE VIEW bb.relay_check_latest AS
WITH checks AS (SELECT host, url, relay, type, port, checked_at, status, reason, ms
                FROM read_parquet('checks/*.parquet') WHERE type <> 'live'),
     -- an ssl row is of the wss relays of its port; the one with no port of the relays with no public certificate. The
     -- port is the digits before the path or the end: the last group of an IPv6 host has a bracket after it
     hosts AS (SELECT DISTINCT c.host, c.relay,
                      CASE WHEN r.network = 'clearnet' AND c.url LIKE 'wss://%'
                           THEN coalesce(TRY_CAST(regexp_extract(c.url, '^wss://[^/]*:([0-9]+)(?:/|$)', 1)
                                                  AS INTEGER), 443) END AS tls_port
               FROM checks AS c LEFT JOIN read_parquet('relays/*.parquet') AS r ON r.url = c.url
               WHERE c.relay IS NOT NULL),
     of_relay AS (SELECT * EXCLUDE (host, url, port) FROM checks WHERE relay IS NOT NULL
                  UNION ALL
                  SELECT h.relay, c.* EXCLUDE (host, url, port, relay)
                  FROM checks AS c JOIN hosts AS h ON h.host = c.host
                  WHERE c.relay IS NULL AND (c.type <> 'ssl' OR c.port IS NOT DISTINCT FROM h.tls_port)),
     latest AS (SELECT * FROM of_relay
                QUALIFY row_number() OVER (PARTITION BY relay, type ORDER BY checked_at DESC, status) = 1)
SELECT c.relay, c.type, c.checked_at, c.status, c.reason, c.ms, r.health
FROM latest AS c LEFT JOIN read_parquet('relays/*.parquet') AS r ON r.url = c.relay;

-- The lookup views, each a macro with the parameters of the view: FROM bb.event_by_id(id := '...'). They read every
-- file of the table: a folder has no index.
CREATE OR REPLACE MACRO bb.event_by_id(id) AS TABLE
SELECT e.* FROM bb.event AS e WHERE e.id = lower(id);

CREATE OR REPLACE MACRO bb.sightings_of(id) AS TABLE
SELECT s.id, s.relay, s.method, s.access, s.import_id, s.first_seen,
       -- a created_at from year 10000 on has no delay that fits: NULL
       CASE WHEN s.method = 'live' AND s.import_id IS NULL AND s.created_at < 253402300800
            THEN epoch_ms(s.first_seen) - CAST(s.created_at AS BIGINT) * 1000 END AS delay_ms
FROM bb.sighting AS s WHERE s.id = lower(id);

CREATE OR REPLACE MACRO bb.events_of(author, kinds) AS TABLE
SELECT e.* FROM bb.event AS e
WHERE e.pubkey = lower(author) AND (len(kinds) = 0 OR list_contains(kinds, e.kind))
ORDER BY e.created_at DESC, e.id;

CREATE OR REPLACE MACRO bb.feed(kind) AS TABLE
SELECT e.* FROM (
  -- a page that ends inside a second holds the highest ids of it, as on the instance
  SELECT p.* FROM bb.event AS p WHERE p.kind = kind ORDER BY p.created_at DESC, p.id DESC LIMIT 100) AS e
ORDER BY e.created_at DESC, e.id;

-- The tags that NIP-01 indexes: a name of one letter, with a value.
CREATE OR REPLACE MACRO bb.tagged(name, value) AS TABLE
SELECT e.id, e.kind, e.pubkey, e.created_at FROM bb.event AS e
WHERE regexp_full_match(name, '[A-Za-z]') AND len(list_filter(e.tags, lambda t: t[1] = name AND t[2] = value)) > 0;

-- The statistics and the current state, computed from the events and the sightings of this folder up to its cut: with a
-- filter, those of the filter. The schema folder holds what these views share.
CREATE SCHEMA IF NOT EXISTS folder;

CREATE OR REPLACE VIEW folder.cut AS
SELECT cut.as_of AS as_of FROM read_json('MANIFEST.json', columns = {cut: 'STRUCT(as_of DATE)'});

-- The day and the month of a created_at, UTC in any time zone of the session. 2106-02-07 holds every later second.
CREATE OR REPLACE MACRO folder.day(t) AS DATE '1970-01-01' + CAST(least(t, 4294967295) // 86400 AS INTEGER);
CREATE OR REPLACE MACRO folder.month(t) AS CAST(date_trunc('month', folder.day(t)) AS DATE);

-- One row per event and canonical relay: the first insert day, and the first time of that day, from any run and from
-- this installation. The name that stands for the relays of an import is no relay.
CREATE OR REPLACE VIEW folder.pair AS
SELECT id, created_at, any_value(kind) AS kind, relay, min(insert_day) AS insert_day,
       arg_min(first_seen, (insert_day, first_seen)) AS first_seen,
       arg_min(first_seen, (insert_day, first_seen)) FILTER (import_id IS NULL) AS first_local
FROM read_parquet('sightings/**/*.parquet', hive_partitioning = false)
WHERE relay NOT IN (SELECT url FROM bb.relay WHERE network = 'import')
GROUP BY id, created_at, relay;

-- The kind registry of the build that wrote this folder, one row per kind or closed range of kinds.
CREATE OR REPLACE VIEW folder.kinds AS
SELECT * FROM (VALUES
  (0, 0, 'user metadata', '01', 'profile'),
  (1, 1, 'short text note', '10', 'note'),
  (3, 3, 'follow list', '02', 'list'),
  (4, 4, 'encrypted direct message', '04', 'message'),
  (5, 5, 'event deletion request', '09', 'moderation'),
  (6, 6, 'repost', '18', 'reaction'),
  (7, 7, 'reaction', '25', 'reaction'),
  (8, 8, 'badge award', '58', 'profile'),
  (9, 9, 'chat message', 'C7', 'group'),
  (11, 11, 'thread', '7D', 'note'),
  (13, 13, 'seal', '59', 'message'),
  (14, 14, 'direct message', '17', 'message'),
  (15, 15, 'file message', '17', 'message'),
  (16, 16, 'generic repost', '18', 'reaction'),
  (17, 17, 'reaction to a website', '25', 'reaction'),
  (20, 20, 'picture', '68', 'media'),
  (21, 21, 'video', '71', 'media'),
  (22, 22, 'short video', '71', 'media'),
  (24, 24, 'public message', 'A4', 'message'),
  (30, 30, 'jester chess event', NULL, 'other'),
  (31, 31, 'external web reference', NULL, 'note'),
  (32, 32, 'hardcopy reference', NULL, 'note'),
  (33, 33, 'prompt reference', NULL, 'note'),
  (40, 40, 'channel creation', '28', 'group'),
  (41, 41, 'channel metadata', '28', 'group'),
  (42, 42, 'channel message', '28', 'group'),
  (43, 43, 'channel hide message', '28', 'group'),
  (44, 44, 'channel mute user', '28', 'group'),
  (54, 54, 'podcast episode', 'F4', 'media'),
  (62, 62, 'request to vanish', '62', 'moderation'),
  (64, 64, 'chess game (pgn)', '64', 'other'),
  (78, 78, 'application-specific data', '78', 'machine'),
  (82, 82, 'medical data (fhir)', NULL, 'other'),
  (443, 443, 'mls key package', 'EE', 'message'),
  (444, 444, 'mls welcome message', 'EE', 'message'),
  (445, 445, 'mls group event', 'EE', 'message'),
  (777, 777, 'spell (saved relay query)', NULL, 'machine'),
  (818, 818, 'wiki merge request', '54', 'note'),
  (1010, 1010, 'text note edit', NULL, 'note'),
  (1014, 1014, 'private group epoch ticket', NULL, 'group'),
  (1018, 1018, 'poll response', '88', 'note'),
  (1021, 1021, 'auction bid', '15', 'market'),
  (1022, 1022, 'auction bid confirmation', '15', 'market'),
  (1040, 1040, 'opentimestamps attestation', '03', 'other'),
  (1059, 1059, 'gift wrap', '59', 'message'),
  (1063, 1063, 'file metadata', '94', 'media'),
  (1064, 1064, 'file data', NULL, 'media'),
  (1065, 1065, 'file data header', NULL, 'media'),
  (1068, 1068, 'poll', '88', 'note'),
  (1073, 1073, 'music track scrobble', NULL, 'media'),
  (1111, 1111, 'comment', '22', 'note'),
  (1163, 1163, 'exclusive content membership', NULL, 'group'),
  (1222, 1222, 'voice message', 'A0', 'media'),
  (1227, 1227, 'scroll', NULL, 'machine'),
  (1234, 1234, 'draft checkpoint', '37', 'note'),
  (1244, 1244, 'voice message comment', 'A0', 'media'),
  (1301, 1301, 'workout record', NULL, 'other'),
  (1311, 1311, 'live chat message', '53', 'media'),
  (1312, 1312, 'live activity raid', NULL, 'media'),
  (1313, 1313, 'live activity clip', NULL, 'media'),
  (1315, 1315, 'road event report', NULL, 'other'),
  (1316, 1316, 'road event confirmation', NULL, 'other'),
  (1337, 1337, 'code snippet', 'C0', 'note'),
  (1617, 1617, 'git patch', '34', 'other'),
  (1618, 1618, 'git pull request', '34', 'other'),
  (1619, 1619, 'git pull request update', '34', 'other'),
  (1621, 1621, 'git issue', '34', 'other'),
  (1622, 1622, 'git reply', '34', 'other'),
  (1630, 1630, 'git status: open', '34', 'other'),
  (1631, 1631, 'git status: applied, merged or resolved', '34', 'other'),
  (1632, 1632, 'git status: closed', '34', 'other'),
  (1633, 1633, 'git status: draft', '34', 'other'),
  (1740, 1740, 'concord timer notice', NULL, 'group'),
  (1808, 1808, 'audio header', NULL, 'media'),
  (1971, 1971, 'problem tracker', NULL, 'other'),
  (1984, 1984, 'report', '56', 'moderation'),
  (1985, 1985, 'label', '32', 'moderation'),
  (1986, 1986, 'relay review', NULL, 'relay'),
  (1987, 1987, 'ai embeddings', NULL, 'machine'),
  (2003, 2003, 'torrent', '35', 'media'),
  (2004, 2004, 'torrent comment', '35', 'media'),
  (2022, 2022, 'coinjoin pool', NULL, 'payment'),
  (3063, 3063, 'software asset', '82', 'other'),
  (3302, 3302, 'concord edit', NULL, 'group'),
  (3303, 3303, 'concord rekey blobs', NULL, 'group'),
  (3306, 3306, 'concord join or leave', NULL, 'group'),
  (3308, 3308, 'concord control edition', NULL, 'group'),
  (3309, 3309, 'concord kick', NULL, 'group'),
  (3310, 3310, 'concord webxdc peer signal', NULL, 'group'),
  (3312, 3312, 'concord guestbook snapshot', NULL, 'group'),
  (3313, 3313, 'concord direct invite', NULL, 'group'),
  (3660, 3660, 'fuel price report', NULL, 'other'),
  (3661, 3661, 'openfumes points award', NULL, 'other'),
  (3662, 3662, 'openfumes fuel price pledge', NULL, 'other'),
  (3663, 3663, 'openfumes pledge claim', NULL, 'other'),
  (3664, 3664, 'station name report', NULL, 'other'),
  (3665, 3665, 'openfumes account move', NULL, 'other'),
  (3666, 3666, 'charging price report', NULL, 'other'),
  (3667, 3667, 'station facilities report', NULL, 'other'),
  (4312, 4312, 'nests admin command', NULL, 'media'),
  (4454, 4454, 'decoupled key client announcement', NULL, 'machine'),
  (4455, 4455, 'decoupled encryption key distribution', NULL, 'machine'),
  (4550, 4550, 'community post approval', '72', 'group'),
  (5000, 5999, 'job request', '90', 'machine'),
  (5128, 5128, 'nsite manifest snapshot', '5A', 'other'),
  (5129, 5129, 'napplet snapshot', NULL, 'other'),
  (6000, 6999, 'job result', '90', 'machine'),
  (6969, 6969, 'zap poll', NULL, 'payment'),
  (7000, 7000, 'job feedback', '90', 'machine'),
  (7374, 7374, 'reserved cashu wallet tokens', '60', 'payment'),
  (7375, 7375, 'cashu wallet tokens', '60', 'payment'),
  (7376, 7376, 'cashu wallet history', '60', 'payment'),
  (7516, 7516, 'geocache log', 'CC', 'other'),
  (7517, 7517, 'geocache proof of find', 'CC', 'other'),
  (8000, 8000, 'relay add member', '43', 'relay'),
  (8001, 8001, 'relay remove member', '43', 'relay'),
  (8333, 8333, 'on-chain zap', NULL, 'payment'),
  (8828, 8828, 'timeline act', NULL, 'note'),
  (9000, 9030, 'group control event', '29', 'group'),
  (9000, 9000, 'group put user', '29', 'group'),
  (9001, 9001, 'group remove user', '29', 'group'),
  (9002, 9002, 'group edit metadata', '29', 'group'),
  (9005, 9005, 'group delete event', '29', 'group'),
  (9007, 9007, 'group creation', '29', 'group'),
  (9008, 9008, 'group deletion', '29', 'group'),
  (9009, 9009, 'group invite creation', '29', 'group'),
  (9010, 9010, 'group update pin list', '29', 'group'),
  (9021, 9021, 'group join request', '29', 'group'),
  (9022, 9022, 'group leave request', '29', 'group'),
  (9041, 9041, 'zap goal', '75', 'payment'),
  (9321, 9321, 'nutzap', '61', 'payment'),
  (9467, 9467, 'tidal login', NULL, 'machine'),
  (9733, 9733, 'private zap', NULL, 'payment'),
  (9734, 9734, 'zap request', '57', 'payment'),
  (9735, 9735, 'zap receipt', '57', 'payment'),
  (9738, 9738, 'tip intent', NULL, 'payment'),
  (9739, 9739, 'tip receipt', NULL, 'payment'),
  (9802, 9802, 'highlight', '84', 'note'),
  (10000, 10000, 'mute list', '51', 'list'),
  (10001, 10001, 'pin list', '51', 'list'),
  (10002, 10002, 'relay list metadata', '65', 'list'),
  (10003, 10003, 'bookmark list', '51', 'list'),
  (10004, 10004, 'communities list', '51', 'list'),
  (10005, 10005, 'public chats list', '51', 'list'),
  (10006, 10006, 'blocked relays list', '51', 'list'),
  (10007, 10007, 'search relays list', '51', 'list'),
  (10008, 10008, 'profile badges', '58', 'profile'),
  (10009, 10009, 'user groups list', '51', 'list'),
  (10011, 10011, 'external identities', '39', 'profile'),
  (10012, 10012, 'favorite relays list', '51', 'list'),
  (10013, 10013, 'private event relay list', '37', 'list'),
  (10015, 10015, 'interests list', '51', 'list'),
  (10019, 10019, 'nutzap mint recommendation', '61', 'payment'),
  (10020, 10020, 'media follows list', '51', 'list'),
  (10021, 10021, 'favorite follow sets list', '51', 'list'),
  (10026, 10026, 'subscribed mute sets list', '51', 'list'),
  (10030, 10030, 'user emoji list', '51', 'list'),
  (10031, 10031, 'user sticker pack list', NULL, 'list'),
  (10037, 10037, 'monero payment info', NULL, 'payment'),
  (10038, 10038, 'monero watcher status', NULL, 'payment'),
  (10040, 10040, 'trusted service providers', '85', 'list'),
  (10044, 10044, 'decoupled key announcement', NULL, 'machine'),
  (10050, 10050, 'direct message relay list', '17', 'list'),
  (10051, 10051, 'key package relay list', 'EE', 'list'),
  (10054, 10054, 'favorite podcasts list', '51', 'list'),
  (10063, 10063, 'blossom server list', 'B7', 'list'),
  (10064, 10064, 'authored podcasts list', '51', 'list'),
  (10067, 10067, 'app catalog relay list', '82', 'list'),
  (10096, 10096, 'file storage server list', '96', 'list'),
  (10101, 10101, 'good wiki authors list', '51', 'list'),
  (10102, 10102, 'good wiki relays list', '51', 'list'),
  (10112, 10112, 'nests server list', NULL, 'list'),
  (10133, 10133, 'payment targets', 'A3', 'payment'),
  (10154, 10154, 'podcast metadata', 'F4', 'media'),
  (10163, 10163, 'exclusive content announcement', NULL, 'group'),
  (10164, 10164, 'authored podcasts', 'F4', 'list'),
  (10166, 10166, 'relay monitor announcement', '66', 'relay'),
  (10312, 10312, 'room presence', '53', 'media'),
  (10317, 10317, 'grasp server list', '34', 'list'),
  (10377, 10377, 'proxy announcement', NULL, 'machine'),
  (10992, 10992, 'installed slash commands list', 'CD', 'list'),
  (11111, 11111, 'transport method announcement', NULL, 'machine'),
  (11871, 11871, 'attestor proficiency', NULL, 'other'),
  (12473, 12473, 'birdex', NULL, 'other'),
  (13194, 13194, 'wallet info', '47', 'payment'),
  (13303, 13303, 'concord invite list', NULL, 'group'),
  (13534, 13534, 'relay membership list', '43', 'relay'),
  (15128, 15128, 'root nsite manifest', '5A', 'other'),
  (15129, 15129, 'root napplet manifest', NULL, 'other'),
  (17375, 17375, 'cashu wallet', '60', 'payment'),
  (19004, 19004, 'room creation permission', NULL, 'relay'),
  (20013, 20013, 'encrypted stream seal', NULL, 'message'),
  (20014, 20014, 'plaintext stream seal', NULL, 'message'),
  (21000, 21000, 'lightning pub rpc', NULL, 'payment'),
  (21001, 21001, 'clink offer', NULL, 'payment'),
  (21002, 21002, 'clink debit', NULL, 'payment'),
  (21003, 21003, 'clink manage', NULL, 'payment'),
  (21059, 21059, 'ephemeral gift wrap', '59', 'message'),
  (22242, 22242, 'client authentication', '42', 'relay'),
  (23194, 23194, 'wallet request', '47', 'payment'),
  (23195, 23195, 'wallet response', '47', 'payment'),
  (23196, 23196, 'wallet notification', NULL, 'payment'),
  (23197, 23197, 'wallet notification', NULL, 'payment'),
  (23311, 23311, 'concord typing indicator', NULL, 'group'),
  (23313, 23313, 'concord voice presence', NULL, 'group'),
  (23333, 23333, 'ephemeral chat room message', NULL, 'group'),
  (23903, 23903, 'wake up', NULL, 'machine'),
  (24133, 24133, 'nostr connect', '46', 'machine'),
  (24242, 24242, 'blossom authorization', 'B7', 'machine'),
  (25050, 25050, 'call offer', NULL, 'message'),
  (25051, 25051, 'call answer', NULL, 'message'),
  (25052, 25052, 'call ice candidate', NULL, 'message'),
  (25053, 25053, 'call hangup', NULL, 'message'),
  (25054, 25054, 'call reject', NULL, 'message'),
  (25055, 25055, 'call renegotiation', NULL, 'message'),
  (27235, 27235, 'http authentication', '98', 'machine'),
  (28934, 28934, 'relay join request', '43', 'relay'),
  (28935, 28935, 'relay invite request', '43', 'relay'),
  (28936, 28936, 'relay leave request', '43', 'relay'),
  (30000, 30000, 'follow set', '51', 'list'),
  (30001, 30001, 'generic list', '51', 'list'),
  (30002, 30002, 'relay set', '51', 'list'),
  (30003, 30003, 'bookmark set', '51', 'list'),
  (30004, 30004, 'curation set', '51', 'list'),
  (30005, 30005, 'video set', '51', 'list'),
  (30006, 30006, 'picture set', '51', 'list'),
  (30007, 30007, 'kind mute set', '51', 'list'),
  (30008, 30008, 'badge set', '58', 'profile'),
  (30009, 30009, 'badge definition', '58', 'profile'),
  (30015, 30015, 'interest set', '51', 'list'),
  (30017, 30017, 'market stall', '15', 'market'),
  (30018, 30018, 'market product', '15', 'market'),
  (30019, 30019, 'marketplace appearance', '15', 'market'),
  (30020, 30020, 'auction product', '15', 'market'),
  (30023, 30023, 'long-form content', '23', 'note'),
  (30024, 30024, 'draft long-form content', '23', 'note'),
  (30029, 30029, 'mute set', '51', 'list'),
  (30030, 30030, 'emoji set', '51', 'list'),
  (30031, 30031, 'sticker pack', NULL, 'list'),
  (30040, 30040, 'curated publication index', NULL, 'note'),
  (30041, 30041, 'curated publication content', NULL, 'note'),
  (30053, 30053, 'nns name', NULL, 'other'),
  (30063, 30063, 'software release', '82', 'other'),
  (30067, 30067, 'pinboard', NULL, 'list'),
  (30078, 30078, 'application-specific data', '78', 'machine'),
  (30166, 30166, 'relay discovery', '66', 'relay'),
  (30267, 30267, 'app curation set', '82', 'list'),
  (30296, 30296, 'interactive story prologue', NULL, 'note'),
  (30297, 30297, 'interactive story scene', NULL, 'note'),
  (30298, 30298, 'interactive story reading state', NULL, 'note'),
  (30311, 30311, 'live event', '53', 'media'),
  (30312, 30312, 'interactive room', '53', 'media'),
  (30313, 30313, 'conference event', '53', 'media'),
  (30315, 30315, 'user status', '38', 'profile'),
  (30382, 30382, 'user trusted assertion', '85', 'machine'),
  (30383, 30383, 'event trusted assertion', '85', 'machine'),
  (30384, 30384, 'addressable trusted assertion', '85', 'machine'),
  (30385, 30385, 'external identifier trusted assertion', '85', 'machine'),
  (30388, 30388, 'slide set', NULL, 'media'),
  (30402, 30402, 'classified listing', '99', 'market'),
  (30403, 30403, 'draft classified listing', '99', 'market'),
  (30509, 30509, 'app identity proof', '82', 'other'),
  (30617, 30617, 'git repository announcement', '34', 'other'),
  (30618, 30618, 'git repository state announcement', '34', 'other'),
  (30818, 30818, 'wiki article', '54', 'note'),
  (30819, 30819, 'wiki redirect', '54', 'note'),
  (30828, 30828, 'timeline card', NULL, 'note'),
  (31234, 31234, 'draft event', '37', 'note'),
  (31337, 31337, 'audio track', NULL, 'media'),
  (31388, 31388, 'link set', NULL, 'list'),
  (31436, 31436, 'gopherhole document', NULL, 'note'),
  (31871, 31871, 'attestation', NULL, 'other'),
  (31872, 31872, 'attestation request', NULL, 'other'),
  (31873, 31873, 'attestor recommendation', NULL, 'other'),
  (31890, 31890, 'feed', NULL, 'list'),
  (31922, 31922, 'date-based calendar event', '52', 'other'),
  (31923, 31923, 'time-based calendar event', '52', 'other'),
  (31924, 31924, 'calendar', '52', 'other'),
  (31925, 31925, 'calendar event rsvp', '52', 'other'),
  (31989, 31989, 'handler recommendation', '89', 'machine'),
  (31990, 31990, 'handler information', '89', 'machine'),
  (31992, 31992, 'slash command definition', 'CD', 'machine'),
  (32267, 32267, 'software application', '82', 'other'),
  (33301, 33301, 'concord public invite bundle', NULL, 'group'),
  (33302, 33302, 'concord community list', NULL, 'group'),
  (33401, 33401, 'exercise template', NULL, 'other'),
  (33534, 33534, 'relay role definition', '43', 'relay'),
  (33660, 33660, 'current station price', NULL, 'other'),
  (33668, 33668, 'openfumes accepted events list', NULL, 'other'),
  (33863, 33863, 'fundraiser', NULL, 'payment'),
  (34128, 34128, 'nsite manifest', '5A', 'other'),
  (34139, 34139, 'music playlist', NULL, 'media'),
  (34235, 34235, 'addressable video', '71', 'media'),
  (34236, 34236, 'addressable short video', '71', 'media'),
  (34550, 34550, 'community definition', '72', 'group'),
  (34551, 34551, 'community rules', NULL, 'group'),
  (35128, 35128, 'named nsite manifest', '5A', 'other'),
  (35129, 35129, 'named napplet manifest', NULL, 'other'),
  (35130, 35130, 'web napp', NULL, 'other'),
  (35131, 35131, 'wasm napp', NULL, 'other'),
  (36787, 36787, 'music track', NULL, 'media'),
  (36820, 36820, 'hitchhiking ride', NULL, 'other'),
  (37515, 37515, 'geocache listing (earlier kind)', NULL, 'other'),
  (37516, 37516, 'geocache listing', 'CC', 'other'),
  (37517, 37517, 'geocache curation list', 'CC', 'list'),
  (37773, 37773, 'bitcoin-otc identity proof', NULL, 'profile'),
  (38000, 38000, 'mint recommendation', '87', 'payment'),
  (38172, 38172, 'cashu mint announcement', '87', 'payment'),
  (38173, 38173, 'fedimint announcement', '87', 'payment'),
  (38383, 38383, 'peer-to-peer order', '69', 'market'),
  (39000, 39009, 'group metadata event', '29', 'group'),
  (39000, 39000, 'group metadata', '29', 'group'),
  (39001, 39001, 'group admins', '29', 'group'),
  (39002, 39002, 'group members', '29', 'group'),
  (39003, 39003, 'group roles', '29', 'group'),
  (39004, 39004, 'group livekit participants', '29', 'group'),
  (39005, 39005, 'group pinned events', '29', 'group'),
  (39067, 39067, 'pin', NULL, 'list'),
  (39089, 39089, 'starter pack', '51', 'list'),
  (39092, 39092, 'media starter pack', '51', 'list'),
  (39701, 39701, 'web bookmark', 'B0', 'list')
) AS k(first, last, name, nip, family);

-- The row of one kind comes before the range that holds it.
CREATE OR REPLACE VIEW bb.kind_day AS
WITH counted AS (SELECT folder.day(created_at) AS day, kind, CAST(count(*) AS UBIGINT) AS events,
                        CAST(sum(content_bytes) AS UBIGINT) AS content_bytes FROM bb.event GROUP BY ALL),
     named AS (SELECT c.kind, k.name, k.nip, k.family FROM (SELECT DISTINCT kind FROM counted) AS c
               JOIN folder.kinds AS k ON c.kind BETWEEN k.first AND k.last
               QUALIFY row_number() OVER (PARTITION BY c.kind ORDER BY k.last - k.first) = 1)
SELECT c.day, c.kind, n.name, n.nip, coalesce(n.family, 'other') AS family, c.events, c.content_bytes,
       (SELECT as_of FROM folder.cut) AS as_of
FROM counted AS c LEFT JOIN named AS n ON n.kind = c.kind;

CREATE OR REPLACE VIEW bb.relay_day AS
SELECT relay, folder.day(created_at) AS day, CAST(count(*) AS UBIGINT) AS events,
       (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair GROUP BY ALL;

CREATE OR REPLACE VIEW bb.relay_kind_month AS
SELECT relay, folder.month(created_at) AS month, kind, CAST(count(*) AS UBIGINT) AS events,
       (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair GROUP BY ALL;

CREATE OR REPLACE VIEW bb.relay_span AS
SELECT relay, min(created_at) AS first_created_at, max(created_at) AS last_created_at, min(first_local) AS first_seen,
       max(first_local) AS last_seen, (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair GROUP BY relay;

CREATE OR REPLACE VIEW bb.author_kind AS
SELECT pubkey, kind, CAST(count(*) AS UBIGINT) AS events, min(created_at) AS first_created_at,
       max(created_at) AS last_created_at, min(insert_day) AS first_insert_day, (SELECT as_of FROM folder.cut) AS as_of
FROM bb.event GROUP BY pubkey, kind;

-- A key whose every event is a gift wrap (kind 1059) is no author. The first week starts on 1970-01-01.
CREATE OR REPLACE VIEW bb.author_day AS
SELECT DISTINCT folder.day(created_at) AS day, pubkey[1:16] AS pubkey_prefix, (SELECT as_of FROM folder.cut) AS as_of
FROM bb.event WHERE kind <> 1059;

CREATE OR REPLACE VIEW bb.active_authors AS
SELECT p.period, greatest(CAST(date_trunc(p.period, a.day) AS DATE), DATE '1970-01-01') AS start,
       CAST(count(DISTINCT a.pubkey) AS UBIGINT) AS authors, (SELECT as_of FROM folder.cut) AS as_of
FROM (SELECT DISTINCT folder.day(created_at) AS day, pubkey FROM bb.event WHERE kind <> 1059) AS a
CROSS JOIN (VALUES ('day'), ('week'), ('month')) AS p(period)
GROUP BY ALL;

CREATE OR REPLACE VIEW bb.author_relay AS
SELECT e.pubkey[1:16] AS pubkey_prefix, p.relay, CAST(count(*) AS UBIGINT) AS events,
       min(p.insert_day) AS first_insert_day, (SELECT as_of FROM folder.cut) AS as_of
FROM folder.pair AS p JOIN bb.event AS e ON e.id = p.id AND e.created_at = p.created_at
WHERE e.kind <> 1059 GROUP BY ALL;

-- The months that ended by the cut, as the instance counts them, among the 1,000 relays with the most events of each.
-- The time before 2020 is one month, 1970-01-01, and that from 2040 has no end. A folder does not say how much of a month
-- the sessions had to cover, so the covered shares are not known here.
CREATE OR REPLACE VIEW bb.overlap AS
WITH held AS (SELECT CASE WHEN p.created_at < 1577836800 THEN DATE '1970-01-01'
                          ELSE folder.month(p.created_at) END AS month, p.id, p.relay, r.relay_id
              FROM folder.pair AS p JOIN bb.relay AS r ON r.url = p.relay WHERE p.created_at < 2208988800),
     ended AS (SELECT * FROM held WHERE month + INTERVAL 1 MONTH <= (SELECT as_of FROM folder.cut)),
     relays AS (SELECT month, relay, count(*) AS events FROM ended GROUP BY month, relay, relay_id
                QUALIFY row_number() OVER (PARTITION BY month ORDER BY count(*) DESC, relay_id) <= 1000),
     top AS (SELECT e.month, e.id, e.relay FROM ended AS e SEMI JOIN relays AS r ON r.month = e.month AND r.relay = e.relay),
     pairs AS (SELECT a.month, a.relay AS relay_a, b.relay AS relay_b, count(*) AS shared
               FROM top AS a JOIN top AS b ON b.month = a.month AND b.id = a.id AND b.relay <> a.relay GROUP BY ALL)
SELECT p.month, p.relay_a, p.relay_b, CAST(p.shared AS UBIGINT) AS shared, CAST(a.events AS UBIGINT) AS events_a,
       CAST(b.events AS UBIGINT) AS events_b, p.shared / (a.events + b.events - p.shared) AS jaccard,
       p.shared / a.events AS a_in_b, p.shared / b.events AS b_in_a, CAST(NULL AS DOUBLE) AS covered_share_a,
       CAST(NULL AS DOUBLE) AS covered_share_b, (SELECT as_of FROM folder.cut) AS as_of
FROM pairs AS p
JOIN relays AS a ON a.month = p.month AND a.relay = p.relay_a
JOIN relays AS b ON b.month = p.month AND b.relay = p.relay_b;

-- The newest created_at wins, then the lowest id. A version dated over a day after its arrival does not compete: the
-- arrival is the first time on a relay up to its insert day, or the end of that day with none.
CREATE OR REPLACE VIEW bb.current AS
WITH version AS (SELECT kind, pubkey, created_at, id, insert_day,
                        CASE WHEN kind >= 30000 THEN coalesce(list_filter(tags, lambda t: t[1] = 'd')[1][2], '')
                             ELSE '' END AS d
                 FROM bb.event
                 WHERE kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999),
     arrival AS (SELECT v.id, min(p.first_seen) AS at
                 FROM version AS v
                 JOIN folder.pair AS p ON p.id = v.id AND p.created_at = v.created_at AND p.insert_day <= v.insert_day
                 GROUP BY v.id)
SELECT v.kind, v.pubkey, v.d, v.created_at, v.id,
       CAST(count(*) OVER (PARTITION BY v.kind, v.pubkey, v.d) AS UBIGINT) AS versions,
       (SELECT as_of FROM folder.cut) AS as_of
FROM version AS v LEFT JOIN arrival AS a ON a.id = v.id
WHERE v.created_at <= 86400 + coalesce(epoch_ms(a.at) // 1000, (v.insert_day - DATE '1970-01-01' + 1) * 86400)
QUALIFY row_number() OVER (PARTITION BY v.kind, v.pubkey, v.d ORDER BY v.created_at DESC, v.id) = 1;

CREATE OR REPLACE MACRO folder.current_rows(of) AS TABLE
SELECT e.pubkey, e.created_at, e.id, e.deletion_requested, e.content, e.tags
FROM bb.event AS e WHERE e.kind = of AND e.id IN (SELECT c.id FROM bb.current AS c WHERE c.kind = of);

CREATE OR REPLACE VIEW bb.current_profile AS SELECT * FROM folder.current_rows(0);
CREATE OR REPLACE VIEW bb.current_follows AS SELECT * FROM folder.current_rows(3);
CREATE OR REPLACE VIEW bb.current_relay_list AS SELECT * FROM folder.current_rows(10002);

-- The valid p tags of each current kind 3, no self-follow.
CREATE OR REPLACE VIEW bb.follows AS
SELECT DISTINCT t[2] AS followed, pubkey AS follower, (SELECT as_of FROM folder.cut) AS as_of
FROM (SELECT pubkey, unnest(tags) AS t FROM bb.current_follows)
WHERE t[1] = 'p' AND regexp_full_match(t[2], '[0-9a-f]{64}') AND t[2] <> repeat('0', 64) AND t[2] <> pubkey;
