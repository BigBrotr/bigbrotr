-- The rows of deletion_vanish after the URL rules: the target is the author, and the scope '' for ALL_RELAYS, 'none'
-- with no relay, which marks nothing, else the relays (docs/spec/statistics.md#deletion).
INSERT INTO deletion_next (tk, target, author, scope, del_ca, last)
SELECT 'v', unhex(author), unhex(author),
       multiIf(every, '', empty(urls), 'none', arrayStringConcat(urls, ' ')) AS scope, max(created_at),
       max((created_at, toFixedString(unhex(request), 32)))
FROM input('author String, urls Array(String), every UInt8, created_at UInt64, request String')
GROUP BY author, scope
