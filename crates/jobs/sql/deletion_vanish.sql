-- The vanish requests (kind 62) of day_new, of one slice {a} to {b} of created_at with the ids {i} to {j}
-- (docs/spec/statistics.md#deletion): the target is the author, and the scope '' with ALL_RELAYS, 'none' with no relay
-- that the URL rules take, which marks nothing, else the canonical relays of relay_urls_part, sorted. The rows with
-- readded = 1 too, as in deletion.sql.
INSERT INTO deletion_slice (tk, target, author, scope, del_ca, last)
SELECT 'v', substring(pubkey, 1, 32), pubkey, if(every, '', if(empty(urls), 'none', arrayStringConcat(urls, ' '))) AS scope,
       max(created_at), max((created_at, id))
FROM (
  SELECT pubkey, created_at, id, max(named = 'ALL_RELAYS') AS every,
         arraySort(groupUniqArrayIf(u.canonical, u.canonical != '')) AS urls
  FROM (
    -- '': a request with no relay has a row too
    SELECT pubkey, created_at, id, arrayJoin(arrayPushBack(arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', tags)), ''))
             AS named
    FROM day_new
    WHERE kind = 62 AND created_at BETWEEN {a:UInt64} AND {b:UInt64}
      AND id BETWEEN unhex({i:String}) AND unhex({j:String})) AS r
  LEFT JOIN (SELECT url, canonical FROM relay_urls_part WHERE canonical != '') AS u ON u.url = r.named
  GROUP BY pubkey, created_at, id)
GROUP BY pubkey, scope
SETTINGS join_algorithm = 'full_sorting_merge'  -- as in write_relay_span.sql
