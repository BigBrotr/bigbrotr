-- The bb.* views of BigBrotr over the files of this folder, for DuckDB. Start DuckDB in the folder that holds this file:
--   duckdb -init views.sql
--   SELECT kind, count(*) AS events FROM bb.events GROUP BY kind ORDER BY events DESC;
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
-- the list names in two ways, whose rows would count twice. Several folders are one record when each holds what came after
-- another of them, or all of an installation: the rows of a folder that is not in the list are in none of the others.
CREATE OR REPLACE VIEW folder.manifest AS
WITH hashed AS (SELECT b.filename, sha256(b.content) AS sha256 FROM read_blob(folder.files('MANIFEST.jso[n]')) AS b)
SELECT regexp_replace(m.filename, '(^|[/\\]+)MANIFEST\.json$', '') AS path, m.created_ms,
       CASE WHEN m.format IS DISTINCT FROM 'bigbrotr.export/2'
            THEN error(concat(m.filename, ' has the format ', m.format, ', and these views read bigbrotr.export/2'))
            WHEN count(*) OVER (PARTITION BY m.filename) > 1
            THEN error(concat('the variable folders names the folder of ', m.filename, ' in two ways'))
            WHEN NOT folder.one() AND m.cut.base_sha256 NOT IN (SELECT h.sha256 FROM hashed AS h)
            THEN error(concat(m.filename, ' holds the rows after ', m.cut.after, ', and the variable folders does not ',
                              'name the folder of the rows before: its MANIFEST.json has the SHA-256 ', m.cut.base_sha256))
            WHEN min(m.source.npub) FILTER (WHERE m.cut.base_sha256 IS NULL) OVER ()
                 <> max(m.source.npub) FILTER (WHERE m.cut.base_sha256 IS NULL) OVER ()
            THEN error('the variable folders names folders of two installations: read those of each alone')
            ELSE m.cut.as_of END AS as_of
FROM read_json(folder.files('MANIFEST.jso[n]'), filename = true, maximum_object_size = 67108864,
               columns = {format: 'VARCHAR', created_ms: 'BIGINT', source: 'STRUCT(npub VARCHAR)',
                          cut: 'STRUCT(as_of DATE, "after" DATE, base_sha256 VARCHAR)'}) AS m;

-- The newest folder: of two with one cut, the later export.
CREATE OR REPLACE VIEW folder.cut AS
SELECT max(m.as_of) AS as_of, arg_max(m.path, (m.as_of, m.created_ms, m.path)) AS newest FROM folder.manifest AS m;

-- One row per relay URL, with its state at the cut of the newest folder that has it. In a public folder a URL that ends in
-- /… stands for each secret path of the host: they are one relay, their own before the main one of an alias.
CREATE OR REPLACE VIEW bb.relay_urls AS
SELECT r.relay_url_id, r.url, r.relay, r.network, r.state, r.state_reason, r.health, r.round_outcome, r.alias_of,
       r.discovered_at, r.discovered_source, r.software, r.version
FROM read_parquet(folder.files('relay_urls/*.parquet'), filename = true) AS r
JOIN folder.manifest AS m ON m.path = folder.path(r.filename, 'relay_urls')
QUALIFY row_number() OVER (PARTITION BY r.url ORDER BY m.as_of DESC, m.created_ms DESC, m.path DESC,
                                       r.relay <> r.url, r.relay_url_id) = 1;

-- The relay of a URL, by its main URL. The rows of a URL that ends in /… say it alone, because its relays can differ.
CREATE OR REPLACE VIEW folder.canonical AS
SELECT r.url, r.relay FROM bb.relay_urls AS r WHERE NOT suffix(r.url, '/…');

-- The state of a copy since the change of the number n. A parameter here has the name of no column: DuckDB would take one
-- for the other.
CREATE OR REPLACE MACRO folder.state(n) AS
  CASE WHEN n = 0 THEN 'found' WHEN n % 2 = 1 THEN 'not_found' ELSE 'found_again' END;
