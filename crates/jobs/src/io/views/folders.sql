-- The bb.* views of BigBrotr over the files of this folder, for DuckDB. Start DuckDB in the folder that holds this file:
--   duckdb -init views.sql
--   SELECT kind, count(*) AS events FROM bb.event GROUP BY kind ORDER BY events DESC;
-- A folder and the ones that were exported after it read as one, at the cut of the newest:
--   SET VARIABLE folders = ['../2026-12-09', '.'];
-- SCHEMA.md says what each column is, MANIFEST.json what the folder holds. A view of the installation that is not in
-- this file needs what no file of the folder has: the state of the instance, its removals or its URL rules.
CREATE SCHEMA IF NOT EXISTS bb;
-- What the views share.
CREATE SCHEMA IF NOT EXISTS folder;

-- The folders that the views read, as paths from where DuckDB runs. Each read of a view looks at the list again.
SET VARIABLE folders = coalesce(getvariable('folders'), ['.']);

CREATE OR REPLACE MACRO folder.list() AS
  list_distinct(list_transform(getvariable('folders'), lambda f: rtrim(f, '/')));
CREATE OR REPLACE MACRO folder.one() AS len(folder.list()) = 1;
CREATE OR REPLACE MACRO folder.files(name) AS list_transform(folder.list(), lambda f: f || '/' || name);
-- The folder of a file of the table name, as the search for files writes it.
CREATE OR REPLACE MACRO folder.path(file, name) AS
  regexp_replace(file, '(^|[/\\]+)' || name || '([/\\]+month=[^/\\]+)?[/\\]+part-[^/\\]+$', '');

-- The name is a pattern, so the search writes the folder of a manifest as it writes the one of a table: also of one that
-- the list names in two ways, whose rows would count twice.
CREATE OR REPLACE VIEW folder.manifest AS
SELECT regexp_replace(m.filename, '(^|[/\\]+)MANIFEST\.json$', '') AS path, m.created_ms,
       CASE WHEN m.format IS DISTINCT FROM 'bigbrotr.export/1'
            THEN error(concat(m.filename, ' has the format ', m.format, ', and these views read bigbrotr.export/1'))
            WHEN count(*) OVER (PARTITION BY m.filename) > 1
            THEN error(concat('the variable folders names the folder of ', m.filename, ' in two ways'))
            ELSE m.cut.as_of END AS as_of
FROM read_json(folder.files('MANIFEST.jso[n]'), filename = true, maximum_object_size = 67108864,
               columns = {format: 'VARCHAR', created_ms: 'BIGINT', cut: 'STRUCT(as_of DATE)'}) AS m;

-- The newest folder: of two with one cut, the later export.
CREATE OR REPLACE VIEW folder.cut AS
SELECT max(m.as_of) AS as_of, arg_max(m.path, (m.as_of, m.created_ms, m.path)) AS newest FROM folder.manifest AS m;

-- One row per relay URL, with its state at the cut of the newest folder that has it. In a public folder a URL that ends in
-- /… stands for each secret path of the host: they are one relay, their own before the canonical one of an alias.
CREATE OR REPLACE VIEW bb.relay AS
SELECT r.relay_id, r.url, r.relay, r.network, r.state, r.state_reason, r.health, r.round_outcome, r.alias_of,
       r.discovered_at, r.discovered_source, r.software, r.version
FROM read_parquet(folder.files('relays/*.parquet'), filename = true) AS r
JOIN folder.manifest AS m ON m.path = folder.path(r.filename, 'relays')
QUALIFY row_number() OVER (PARTITION BY r.url ORDER BY m.as_of DESC, m.created_ms DESC, m.path DESC,
                                       r.relay <> r.url, r.relay_id) = 1;

-- The canonical relay of a URL. The rows of a URL that ends in /… say it alone, because its relays can differ.
CREATE OR REPLACE VIEW folder.canonical AS
SELECT r.url, r.relay FROM bb.relay AS r WHERE NOT suffix(r.url, '/…');

