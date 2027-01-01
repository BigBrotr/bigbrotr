-- The current state and the counts by author, computed from the events and the copies of the folders up to the cut: with a
-- filter, those of the filter.

CREATE OR REPLACE VIEW bb.author_kinds AS
SELECT pubkey, kind, CAST(count(*) AS UBIGINT) AS events, min(created_at) AS first_created_at,
       max(created_at) AS last_created_at, min(insert_day) AS first_insert_day, (SELECT as_of FROM folder.cut) AS as_of
FROM bb.events GROUP BY pubkey, kind;

-- The newest created_at wins, then the lowest id. A version dated over a day after its arrival does not compete: the
-- arrival is the first time on a relay up to its insert day, or the end of that day when no relay had it first on it.
CREATE OR REPLACE VIEW bb.current_versions AS
WITH version AS (SELECT kind, pubkey, created_at, id, insert_day,
                        CASE WHEN kind >= 30000 THEN coalesce(folder.tag(tags, 'd'), '') ELSE '' END AS d
                 FROM bb.events
                 WHERE kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999),
     arrival AS (SELECT v.id, min(c.noticed_at) AS at
                 FROM version AS v
                 JOIN folder.change AS c ON c.id = v.id AND c.created_at = v.created_at AND c.insert_day <= v.insert_day
                 WHERE c.change_number = 0 AND c.relay NOT IN (SELECT url FROM bb.relay_urls WHERE network = 'import')
                 GROUP BY v.id HAVING max(c.insert_day) = any_value(v.insert_day))
SELECT v.kind, v.pubkey, v.d, v.created_at, v.id,
       CAST(count(*) OVER (PARTITION BY v.kind, v.pubkey, v.d) AS UBIGINT) AS versions,
       (SELECT as_of FROM folder.cut) AS as_of
FROM version AS v LEFT JOIN arrival AS a ON a.id = v.id
WHERE v.created_at <= 86400 + coalesce(epoch_ms(a.at) // 1000, (v.insert_day - DATE '1970-01-01' + 1) * 86400)
QUALIFY row_number() OVER (PARTITION BY v.kind, v.pubkey, v.d ORDER BY v.created_at DESC, v.id) = 1;

CREATE OR REPLACE MACRO folder.current_rows(of) AS TABLE
SELECT e.pubkey, e.created_at, e.id, e.deletion_requested, e.content, e.tags
FROM bb.events AS e WHERE e.kind = of AND e.id IN (SELECT c.id FROM bb.current_versions AS c WHERE c.kind = of);

CREATE OR REPLACE VIEW bb.current_profiles AS SELECT * FROM folder.current_rows(0);
CREATE OR REPLACE VIEW bb.current_follows AS SELECT * FROM folder.current_rows(3);
CREATE OR REPLACE VIEW bb.current_relay_lists AS SELECT * FROM folder.current_rows(10002);

-- The valid p tags of each current kind 3, no self-follow.
CREATE OR REPLACE VIEW bb.follows AS
SELECT DISTINCT t[2] AS followed, pubkey AS follower, (SELECT as_of FROM folder.cut) AS as_of
FROM (SELECT pubkey, unnest(tags) AS t FROM bb.current_follows)
WHERE t[1] = 'p' AND regexp_full_match(t[2], '[0-9a-f]{64}') AND t[2] <> repeat('0', 64) AND t[2] <> pubkey;
