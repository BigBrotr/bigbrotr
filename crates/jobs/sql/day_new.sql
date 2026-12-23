-- The events whose first body row has an insert day of {d1} to {d2}, one slice {a} to {b} of created_at
-- (docs/spec/statistics.md#day-job). {every}: as in day_pairs. What is new is found in events, never in sightings
-- (docs/spec/statistics.md#no-sighting); level, tags and content are those of the row that FINAL keeps. The arrival is
-- from day_events, or the end of the insert day of an event with no sighting.
-- With {facets} true each event has its facets (docs/spec/statistics.md#day-tags), and the slice takes two sends: with
-- {content} true the kinds whose content is read, with {content} false every other kind, and then no content is read.
-- With {facets} false one send gives every kind, with no facet.
INSERT INTO day_new_slice
SELECT e.kind, e.pubkey, e.created_at, e.id, e.content_len, e.lvl,
       if(e.kind IN (0, 3, 5, 62) OR e.kind BETWEEN 10000 AND 19999 OR e.kind BETWEEN 30000 AND 39999, e.tg, []) AS tags,
       e.exp, e.fi,
       if(de.x = 0, toDateTime64(toDate(e.fi) + 1, 3, 'UTC'), de.fs) AS arrival,
       has({removed_ev:Array(UInt32)},
           multiIf(e.created_at < 1577836800, 0, e.created_at >= 2208988800, 1,
                   toYYYYMM(toDateTime(least(e.created_at, 4294967295))))) AS readded,
       if(e.lvl = 'meta', [], arrayConcat(e.fc, e.cf)) AS facets
FROM (
  SELECT kind, pubkey, created_at, id, any(content_len) AS content_len,
         argMax(events.level, events.ver) AS lvl,
         argMax(events.tags, events.ver) AS tg,
         toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', tg)[2]) AS exp,
         -- the facets of the tags
         if(NOT {facets:Bool} OR kind = 1059, [], arrayDistinct(arrayConcat(
           arrayMap(t -> ('tag', substringUTF8(t[1], 1, 32)), arrayFilter(t -> length(t) >= 1, tg)),
           if(kind = 1, arrayMap(t -> ('hashtag', substringUTF8(lowerUTF8(t[2]), 1, 64)),
                                 arrayFilter(t -> t[1] = 't' AND length(t) >= 2 AND t[2] != '', tg)), []),
           arrayMap(t -> ('client', substringUTF8(t[2], 1, 64)),
                    arraySlice(arrayFilter(t -> t[1] = 'client' AND length(t) >= 2 AND t[2] != '', tg), 1, 1)),
           arrayMap(t -> ('bridge', substringUTF8(lowerUTF8(t[3]), 1, 32)),
                    arraySlice(arrayFilter(t -> t[1] = 'proxy' AND length(t) >= 3 AND t[3] != '', tg), 1, 1)),
           arrayMap(u -> ('media_host', substringUTF8(lowerUTF8(domain(u)), 1, 80)),
                    arrayFilter(u -> domain(u) != '', arrayFlatten(arrayMap(
                      t -> arrayMap(x -> substring(x, 5), arrayFilter(x -> startsWith(x, 'url '), arraySlice(t, 2))),
                      arrayFilter(t -> t[1] = 'imeta', tg))))),
           if(kind = 1984, arrayMap(t -> ('report_type', substringUTF8(lowerUTF8(t[3]), 1, 32)),
                                    arrayFilter(t -> t[1] IN ('p', 'e') AND length(t) >= 3 AND t[3] != '', tg)), []),
           if(kind = 1, [('note', multiIf(arrayExists(t -> t[1] = 'e' AND (length(t) < 4 OR t[4] != 'mention'), tg), 'reply',
                                          arrayExists(t -> t[1] = 'q', tg), 'quote', 'note'))], []),
           if(kind = 7, arrayMap(t -> ('reacted', unhex(t[2])), arrayFilter(t -> unhex(t[2]) != pubkey, arraySlice(
                arrayReverse(arrayFilter(t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$'), tg)), 1, 1))), []),
           if(kind = 1984, arrayMap(t -> ('reported', unhex(t[2])), arrayFilter(
                t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$') AND unhex(t[2]) != pubkey, tg)), [])))) AS fc,
         -- the facets of the content
         argMax(if({content:Bool} AND events.level = 'full', arrayConcat(
           if(kind = 7, [('reaction', multiIf(content IN ('+', ''), '+', content = '-', '-',
                startsWith(content, ':') AND endsWith(content, ':'), 'custom', lengthUTF8(content) <= 8, 'short', 'other'))], []),
           if(kind != 7 AND position(content, 'nsec1') > 0 AND match(content, 'nsec1[02-9ac-hj-np-z]{58}'), [('nsec', 'form')], [])),
           []), events.ver) AS cf,
         min(ins) AS fi
  FROM events
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d2:UInt16}
    AND if(NOT {facets:Bool}, true,
           if({content:Bool}, kind IN (0, 1, 7, 42, 1111, 30023), kind NOT IN (0, 1, 7, 42, 1111, 30023)))
    AND ({every:Bool} OR (kind, pubkey, created_at, id) IN (
      SELECT kind, pubkey, created_at, id FROM events
      WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
        AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})))
  GROUP BY kind, pubkey, created_at, id
  HAVING fi BETWEEN {d1:UInt16} AND {d2:UInt16}
) AS e
LEFT JOIN (
  SELECT created_at, id, x, fs FROM day_events
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
) AS de ON de.created_at = e.created_at AND de.id = e.id AND de.x = e.fi
