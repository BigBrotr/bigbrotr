-- What the authors {p} to {q} change in relay_declared from the insert day {d0} to {d2} (docs/spec/statistics.md
-- #declared-by-day): what they give now less what they gave then. {d0} = 0: all that they give now. An author changes
-- something with a new pair of author_relay or a new list of kind 10002 on these days; the list of a day is the newest of
-- the insert days up to it. A relay that entered the registry after {d0} had no pair then.
INSERT INTO relay_declared_slice
WITH
  toFixedString(unhex(substring({p:String}, 1, 16)), 8) AS p8,
  toFixedString(unhex(substring({q:String}, 1, 16)), 8) AS q8,
  authors AS (
    SELECT DISTINCT pk8 FROM author_relay
    WHERE ins > {d0:UInt16} AND ins <= {d2:UInt16} AND pk8 BETWEEN p8 AND q8
    UNION DISTINCT
    SELECT toFixedString(substring(pubkey, 1, 8), 8) FROM write_relay_span
    WHERE url = '' AND ins > {d0:UInt16} AND ins <= {d2:UInt16} AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})),
  -- both lists of an author
  both AS (
    SELECT pubkey, argMaxIf(list, (t_from, bitNot(list)), ins <= {d0:UInt16}) AS list_then,
           argMax(list, (t_from, bitNot(list))) AS list_now
    FROM write_relay_span
    WHERE url = '' AND ins <= {d2:UInt16} AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
      AND ({d0:UInt16} = 0 OR toFixedString(substring(pubkey, 1, 8), 8) IN (SELECT pk8 FROM authors))
    GROUP BY pubkey),
  -- their relays: an author can have more lists than the memory holds, so no other one is held
  lists AS (
    SELECT toFixedString(substring(w.pubkey, 1, 8), 8) AS pk8,
           dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id) AS relay,
           max(w.list = b.list_then) AS named_then, max(w.list = b.list_now) AS named_now
    FROM write_relay_span AS w
    INNER JOIN both AS b ON b.pubkey = w.pubkey
    INNER JOIN relays AS r ON r.url = w.url
    WHERE w.url != '' AND w.pubkey BETWEEN unhex({p:String}) AND unhex({q:String})
      AND (w.pubkey, w.list) IN (SELECT pubkey, arrayJoin([list_then, list_now]) FROM both)
    GROUP BY pk8, relay),
  pairs AS (
    SELECT pk8, relay, toInt64(sumIf(n, ins <= {d0:UInt16})) AS n_then, toInt64(sum(n)) AS n_now
    FROM author_relay FINAL
    WHERE ins <= {d2:UInt16} AND pk8 BETWEEN p8 AND q8 AND ({d0:UInt16} = 0 OR pk8 IN (SELECT pk8 FROM authors))
    GROUP BY pk8, relay
    HAVING n_now > 0)
SELECT p.relay AS relay, sum(p.n_now - p.n_then) AS events,
       sum(p.n_now * l.named_now - p.n_then * l.named_then) AS declared,
       sum(toInt64(1) - (p.n_then > 0)) AS authors_seen,
       sum(toInt64(l.named_now) - (p.n_then > 0) * l.named_then) AS declared_authors
FROM pairs AS p LEFT JOIN lists AS l ON l.pk8 = p.pk8 AND l.relay = p.relay
GROUP BY relay
SETTINGS join_use_nulls = 0, optimize_aggregation_in_order = 1
