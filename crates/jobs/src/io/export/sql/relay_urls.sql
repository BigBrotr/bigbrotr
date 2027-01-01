-- The relay URLs of the registry that were known at a cut, each with its state at that cut (docs/spec/data.md#export):
-- two folders of one cut hold the same states however many days lie between them.
WITH
  (SELECT (groupArray(id), groupArray(url)) FROM (
{{urls}}
  )) AS urls,
{{texts}}
SELECT
  r.id AS k1,
  400 AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  r.id AS relay_url_id,
  transform(r.id, urls.1, urls.2, '') AS url,
  transform(dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(r.id), r.id), urls.1, urls.2, '') AS relay,
  toString(r.network) AS network,
  nullIf(toString(l.state), '') AS state,
  nullIf(l.state_reason, '') AS state_reason,
  nullIf(toString(l.health), '') AS health,
  nullIf(toString(l.round_outcome), '') AS round_outcome,
  if(l.state = 'alias',
     transform(dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(l.alias_of), l.alias_of), urls.1, urls.2, ''),
     NULL) AS alias_of,
  r.discovered_at AS discovered_at,
  toString(r.discovered_source) AS discovered_source,
  shown(JSONExtract(f.facts, 'software', 'Nullable(String)'), r.host) AS software,
  shown(JSONExtract(f.facts, 'version', 'Nullable(String)'), r.host) AS version
FROM relay_urls AS r FINAL
LEFT JOIN (SELECT relay_url_id, argMax(to_state, at) AS state,
                  toString(argMaxIf(reason, at, from_state != to_state)) AS state_reason,
                  argMax(health, at) AS health, argMax(round_outcome, at) AS round_outcome,
                  argMax(alias_of, at) AS alias_of
           FROM relay_state_log WHERE toUInt16(toDate(at, 'UTC')) <= {as_of:UInt16} GROUP BY relay_url_id) AS l
       ON l.relay_url_id = r.id
-- what the document of the latest nip11 check that ran up to the cut states; a check that got none leaves its relay out
LEFT JOIN (SELECT c.relay_url_id AS relay_url_id, d.facts AS facts
           FROM (SELECT relay_url_id, argMax(tuple(doc), at).1 AS doc FROM checks
                 WHERE type = 'nip11' AND status != 'skip' AND toUInt16(toDate(at, 'UTC')) <= {as_of:UInt16} GROUP BY relay_url_id) AS c
           INNER JOIN (SELECT sha256, argMax(facts, rule_version) AS facts FROM docs GROUP BY sha256) AS d
                   ON d.sha256 = c.doc) AS f ON f.relay_url_id = r.id
WHERE toUInt16(toDate(r.discovered_at, 'UTC')) <= {as_of:UInt16}
  AND ({relay:UInt32} = 0 OR dictGetOrDefault('relay_of_url_now', 'relay_id', toUInt64(r.id), r.id) = {relay:UInt32})
SETTINGS join_use_nulls = 0
