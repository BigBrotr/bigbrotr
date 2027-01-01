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
CREATE OR REPLACE VIEW bb.events AS
SELECT e.* FROM folder.event_row AS e WHERE folder.one()
UNION ALL
SELECT DISTINCT ON (e.id) e.* FROM folder.event_row AS e WHERE NOT folder.one();

-- One row for each time that a copy, one event at one URL of a relay, was found, not found any more, or found again, by
-- how that was noticed. The newest folder says the relay of a URL.
CREATE OR REPLACE VIEW bb.copy_changes AS
SELECT c.id, c.created_at, any_value(c.kind) AS kind, coalesce(r.relay, c.relay) AS relay, c.url, c.change_number,
       folder.state(c.change_number) AS state, c.method, c.with_login, c.import_id,
       make_timestamptz(min(c.noticed_ms) * 1000) AS noticed_at, CAST(NULL AS DATE) AS insert_day
FROM read_json(folder.files('copy_changes/**/*.jsonl.zst'), format = 'newline_delimited', hive_partitioning = false,
               columns = {id: 'VARCHAR', created_at: 'UBIGINT', kind: 'USMALLINT', url: 'VARCHAR', relay: 'VARCHAR',
                          change_number: 'USMALLINT', method: 'VARCHAR', with_login: 'BOOLEAN', import_id: 'USMALLINT',
                          noticed_ms: 'BIGINT'}) AS c
LEFT JOIN folder.canonical AS r ON r.url = c.url
GROUP BY c.id, c.created_at, coalesce(r.relay, c.relay), c.url, c.change_number, c.method, c.with_login, c.import_id;

