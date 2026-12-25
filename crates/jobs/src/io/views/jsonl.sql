CREATE OR REPLACE VIEW folder.event_row AS
SELECT e.id, e.pubkey, e.kind, e.created_at, e.tags, e.content, e.sig, 'full' AS level,
       CAST(strlen(e.content) AS UINTEGER) AS received_bytes, CAST(NULL AS DATE) AS insert_day,
       CAST(NULL AS BOOLEAN) AS deletion_requested, CAST(NULL AS BOOLEAN) AS expired,
       CAST(NULL AS BOOLEAN) AS vanish_requested
FROM read_json(folder.files('events/**/*.jsonl.zst'), format = 'newline_delimited', hive_partitioning = false,
               maximum_object_size = 268435456,
               columns = {id: 'VARCHAR', pubkey: 'VARCHAR', created_at: 'UBIGINT', kind: 'USMALLINT',
                          tags: 'VARCHAR[][]', content: 'VARCHAR', sig: 'VARCHAR'}) AS e;

-- One row per signed event. The lines hold the event alone, so the day it entered and the three marks are NULL. Each
-- column names its table: DuckDB 2.0.1 refuses a macro with a parameter id over a view that names a column id alone.
CREATE OR REPLACE VIEW bb.event AS
SELECT e.* FROM folder.event_row AS e WHERE folder.one()
UNION ALL
SELECT DISTINCT ON (e.id) e.* FROM folder.event_row AS e WHERE NOT folder.one();

-- One row per event, canonical relay, method, access and import run. created_at and kind are those of the event: NULL
-- when the folder left the event out, because the installation does not keep its content. The newest folder says the
-- canonical relay of a URL.
CREATE OR REPLACE VIEW bb.sighting AS
SELECT s.id, any_value(e.created_at) AS created_at, any_value(e.kind) AS kind, coalesce(r.relay, s.relay) AS relay,
       s.method, s.access, s.import_id, make_timestamptz(min(s.first_seen_ms) * 1000) AS first_seen,
       CAST(NULL AS DATE) AS insert_day
FROM read_json(folder.files('sightings/**/*.jsonl.zst'), format = 'newline_delimited', hive_partitioning = false,
               columns = {id: 'VARCHAR', url: 'VARCHAR', relay: 'VARCHAR', method: 'VARCHAR', access: 'VARCHAR',
                          import_id: 'USMALLINT', first_seen_ms: 'BIGINT'}) AS s
LEFT JOIN folder.canonical AS r ON r.url = s.url
LEFT JOIN bb.event AS e ON e.id = s.id
GROUP BY s.id, coalesce(r.relay, s.relay), s.method, s.access, s.import_id;

