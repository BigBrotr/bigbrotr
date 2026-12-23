-- The pairs of an event of one slice {a} to {b} with the ids {i} to {j} and a relay that could be expected to hold it: a
-- declared write relay of its author at created_at, or one that served it to this installation, with what the relay did
-- (docs/spec/statistics.md#selective-absence, conditions 1 to 5). The view expected_pairs ends condition 1: it needs the
-- whole month of the author.
INSERT INTO absence_pairs_slice
WITH
  toDateTime64(toDate({d:UInt16}) + 1, 3, 'UTC') AS cut,
  -- the relays of each event: given, a copy came from there, by any source; served, to this installation
  seen AS (
    SELECT created_at, id, groupArray((r, given, served)) AS relays, min(at) AS first
    FROM (SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r,
                 max(method NOT IN ('neg', 'neg_auth')) AS given,
                 max(src = 0 AND method NOT IN ('neg', 'neg_auth', 'import')) AS served, min(first_seen) AS at
          FROM sightings
          WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
            AND ins <= {d:UInt16} AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
          GROUP BY created_at, id, r)
    GROUP BY created_at, id),
  -- the write relays of each version of a list; none for a version that is stored with no tags
  lists AS (
    SELECT w.pubkey AS pubkey, w.t_from AS t_from,
           groupUniqArrayIf(dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id), r.id != 0) AS relays
    FROM write_relay_span AS w FINAL LEFT JOIN relays AS r ON r.url = w.url
    WHERE w.t_from < w.t_to AND w.marker != 'read' AND w.pubkey IN (
      SELECT pubkey FROM events
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND ins <= {d:UInt16})
    GROUP BY w.pubkey, w.t_from),
  windows AS (
    SELECT r, groupArray((t_from, t_to, skipped, last, audit)) AS rows
    FROM (SELECT relay AS r, t_from, t_to, skipped, audit, max(ended) AS last
          FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16}) GROUP BY r, t_from, t_to, skipped, audit)
    GROUP BY r),
  horizons AS (
    SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS r, groupArray((t_from, t_min)) AS rows
    FROM retention WHERE t_from <= {b:UInt64} AND t_min > {a:UInt64} AND at < cut GROUP BY r),
  limits AS (
    SELECT relay AS r, JSONExtract(facts, 'limitation', 'max_content_length', 'Nullable(UInt64)') AS most FROM nip11_facts),
  gone AS (
    SELECT f.created_at AS created_at, f.id AS id, f.relay AS r,
           multiIf(f.horizon, 'retention', c.cause = '', 'unexplained', c.cause) AS cause
    FROM removals_in_force(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String}, d = {d:UInt16}) AS f
    LEFT ANY JOIN gone_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String},
                              since = toDateTime64(0, 3, 'UTC'), until = toDateTime64(toDate({d:UInt16}) + 1, 3, 'UTC')) AS c
      ON c.created_at = f.created_at AND c.id = f.id AND c.relay = f.relay AND c.at = f.at),
  pairs AS (
    SELECT e.created_at AS created_at, e.id AS id, e.kind AS kind, e.pubkey AS author, e.content_len AS size,
           e.vanished AS vanished, seen.relays AS on_relays, seen.first AS first, lists.relays AS declared_on,
           arrayJoin(arrayDistinct(arrayConcat(declared_on, arrayMap(x -> x.1, arrayFilter(x -> x.3, on_relays))))) AS r
    FROM event_causes(a = {a:UInt64}, b = {b:UInt64}, i = {i:String}, j = {j:String},
                      since = toDateTime64(0, 3, 'UTC'), until = toDateTime64(0, 3, 'UTC'), gone = 0) AS e
    INNER JOIN seen ON seen.created_at = e.created_at AND seen.id = e.id
    ASOF LEFT JOIN lists ON lists.pubkey = e.pubkey AND lists.t_from <= e.created_at
    WHERE NOT e.superseded AND NOT e.deleted AND (e.expires = 0 OR e.expires >= toUnixTimestamp(cut)))
SELECT p.r, p.author, p.kind, p.created_at, p.id,
       multiIf(arrayCount(x -> x.2 AND x.1 != p.r, p.on_relays) < 3, 'out',
               NOT reached, 'refused_or_never',
               gone.cause = 'unexplained' AND arrayExists(x -> x.1 = p.r AND x.2, p.on_relays) AND audited, 'removed',
               'present') AS class,
       arrayExists(w -> w.5, asked) AS audited, has(p.declared_on, p.r) AS declared,
       arrayExists(x -> x.1 = p.r AND x.3, p.on_relays) AS served, arrayExists(x -> x.1 = p.r, p.on_relays) AS reached
FROM pairs AS p
LEFT JOIN windows ON windows.r = p.r
LEFT JOIN limits ON limits.r = p.r
LEFT JOIN horizons ON horizons.r = p.r
LEFT JOIN gone ON gone.created_at = p.created_at AND gone.id = p.id AND gone.r = p.r
-- the sessions that asked for the event an hour after it was first seen anywhere, or later
WHERE notEmpty(arrayFilter(w -> w.1 <= p.created_at AND p.created_at < w.2 AND w.4 >= p.first + toIntervalHour(1)
                                AND NOT arrayExists(s -> s.1 <= p.kind AND p.kind <= s.2, w.3), windows.rows) AS asked)
  AND NOT hasAny(p.vanished, [0, p.r]) AND ifNull(limits.most >= p.size, 1)
  -- below a horizon in force: any one, for a relay that never gave the event
  AND gone.cause != 'retention' AND (reached OR NOT arrayExists(h -> h.1 <= p.created_at AND p.created_at < h.2, horizons.rows))
