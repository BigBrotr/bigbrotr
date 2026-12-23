-- The body rows of the insert days {d1} to {d2}, copied once for a pass (docs/spec/statistics.md#day-job), so that no
-- slice reads events again: its key begins with the kind and the author, and a slice is a range {a} to {b} of
-- created_at with the ids {i} to {j}. No grouping: each row of a key is a row here. {bodies}: with false the tags are
-- not read. With {facets} true each row has its facets (docs/spec/statistics.md#day-tags), and the copy takes two
-- sends: with {content} true the kinds whose content is read, with {content} false every other kind, and then no
-- content is read.
INSERT INTO day_bodies_slice
WITH
  -- the events that an event refers to: the parent of a note or a comment by its marker, else its last e tag (NIP-10,
  -- NIP-22), the last e tag of a reaction (NIP-25), the first one of a repost and of a zap receipt, and each quote
  arrayFilter(t -> t[1] IN ('e', 'q') AND match(t[2], '^[0-9a-f]{64}$'),
              if({facets:Bool} AND kind IN (1, 6, 7, 16, 1111, 9735), tags, [])) AS refs,
  arrayFilter(t -> t[1] = 'e', refs) AS cites,
  multiIf(kind = 7, '+', kind IN (6, 16), 'x', kind = 9735, 'z', 'r') AS letter
SELECT kind, pubkey, created_at, id, content_len, level,
       if({bodies:Bool} AND (kind IN (0, 3, 5, 62) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999),
          tags, []),
       if(level = 'meta', [], arrayConcat(
     -- the facets of the tags
     if(NOT {facets:Bool} OR kind IN one_time_kinds, [], arrayDistinct(arrayConcat(
       arrayMap(t -> ('tag', substringUTF8(t[1], 1, 32)), arrayFilter(t -> length(t) >= 1, tags)),
       if(kind = 1, arrayMap(t -> ('hashtag', substringUTF8(lowerUTF8(t[2]), 1, 64)),
                             arrayFilter(t -> t[1] = 't' AND length(t) >= 2 AND t[2] != '', tags)), []),
       arrayMap(t -> ('client', substringUTF8(t[2], 1, 64)),
                arraySlice(arrayFilter(t -> t[1] = 'client' AND length(t) >= 2 AND t[2] != '', tags), 1, 1)),
       arrayMap(t -> ('bridge', substringUTF8(lowerUTF8(t[3]), 1, 32)),
                arraySlice(arrayFilter(t -> t[1] = 'proxy' AND length(t) >= 3 AND t[3] != '', tags), 1, 1)),
       arrayMap(u -> ('media_host', substringUTF8(lowerUTF8(domain(u)), 1, 80)),
                arrayFilter(u -> domain(u) != '', arrayFlatten(arrayMap(
                  t -> arrayMap(x -> substring(x, 5), arrayFilter(x -> startsWith(x, 'url '), arraySlice(t, 2))),
                  arrayFilter(t -> t[1] = 'imeta', tags))))),
       if(kind = 1984, arrayMap(t -> ('report_type', substringUTF8(lowerUTF8(t[3]), 1, 32)),
                                arrayFilter(t -> t[1] IN ('p', 'e') AND length(t) >= 3 AND t[3] != '', tags)), []),
       if(kind = 1, [('note', multiIf(arrayExists(t -> t[1] = 'e' AND (length(t) < 4 OR t[4] != 'mention'), tags), 'reply',
                                      arrayExists(t -> t[1] = 'q', tags), 'quote', 'note'))], []),
       if(kind = 7, arrayMap(t -> ('reacted', unhex(t[2])), arrayFilter(t -> unhex(t[2]) != pubkey, arraySlice(
            arrayReverse(arrayFilter(t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$'), tags)), 1, 1))), []),
       arrayMap(x -> ('cited', x), arrayConcat(
         arrayMap(t -> concat(letter, unhex(t[2])), arraySlice(multiIf(
           kind IN (1, 1111), arrayConcat(arrayFilter(t -> t[4] = 'reply', cites), arrayFilter(t -> t[4] = 'root', cites),
                                          arrayReverse(arrayFilter(t -> t[4] != 'mention', cites))),
           kind = 7, arrayReverse(cites), cites), 1, 1)),
         arrayMap(t -> concat('q', unhex(t[2])), arrayFilter(t -> t[1] = 'q' AND kind IN (1, 1111), refs)))),
       if(kind = 1984, arrayMap(t -> ('reported', unhex(t[2])), arrayFilter(
            t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$') AND unhex(t[2]) != pubkey, tags)), [])))),
     -- the facets of the content
     if({content:Bool} AND level = 'full', arrayConcat(
       if(kind = 7, [('reaction', multiIf(content IN ('+', ''), '+', content = '-', '-',
            startsWith(content, ':') AND endsWith(content, ':'), 'custom', lengthUTF8(content) <= 8, 'short', 'other'))], []),
       if(kind != 7 AND position(content, 'nsec1') > 0 AND match(content, 'nsec1[02-9ac-hj-np-z]{58}'), [('nsec', 'form')], [])),
       []))),
       ver, ins
FROM events
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
  AND if(NOT {facets:Bool}, true,
         if({content:Bool}, kind IN (0, 1, 7, 42, 1111, 30023), kind NOT IN (0, 1, 7, 42, 1111, 30023)))
