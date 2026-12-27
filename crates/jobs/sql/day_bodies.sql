-- The body rows of the insert days {d1} to {d2}, copied once for a pass (docs/spec/statistics.md#day-job), so that no
-- slice reads events again: its key begins with the kind and the author, and a slice is a range {a} to {b} of
-- created_at with the ids {i} to {j}. A statement copies whole months, or the authors {p} to {q} of one
-- (docs/spec/statistics.md#one-copy). No grouping: each row of a key is a row here. {bodies}: with false the tags are
-- not read; with true the requests to delete keep them, and an addressable event its d tag. With {facets} true each row has its facets (docs/spec/statistics.md#day-tags), and the copy takes two
-- sends: with {content} true the kinds whose content is read, with {content} false every other kind, and then no
-- content is read. With {receipts} true a zap receipt has what it states. {kinds}: only these kinds; none: every kind.
-- {restricted}: the kinds that a relay serves only to a party: a facet table names no word of them. {events}: the table
-- events, or the copy of a repair (docs/spec/statistics.md#moved).
INSERT INTO day_bodies_slice
WITH
  -- the events that an event refers to: the parent of a note or a comment by its marker, else its last e tag (NIP-10,
  -- NIP-22), the last e tag of a reaction (NIP-25), the first one of a repost and of a zap receipt, and the first 100
  -- quotes
  arrayFilter(t -> t[1] IN ('e', 'q') AND match(t[2], '^[0-9a-f]{64}$'),
              if({facets:Bool} AND kind IN (1, 6, 7, 16, 1111, 9735), tags, [])) AS refs,
  arrayFilter(t -> t[1] = 'e', refs) AS cites,
  multiIf(kind = 7, '+', kind IN (6, 16), 'x', kind = 9735, 'z', 'r') AS letter,

  -- What a zap receipt states, and its class but for the repeat, which only zap_invoice knows
  -- (docs/spec/statistics.md#zap-month). Each step gives its values a name, because the engine computes a lambda again at
  -- each use of its value.
  (list, name) -> arrayFirst(t -> t[1] = name, list)[2] AS first_of,
  text -> if(match(text, '^[0-9a-f]{64}$'), text, '') AS key_of,
  -- its first tag of each name
  arrayMap(list -> (first_of(list, 'bolt11'), first_of(list, 'description'),
                    key_of(first_of(list, 'p')), key_of(first_of(list, 'e')), key_of(first_of(list, 'P'))),
           if({receipts:Bool} AND kind = 9735 AND level != 'meta', [tags], [])) AS receipt_1,
  -- the invoice in lower case, mixed case is none; head: up to its last 1, which ends the readable part; the request,
  -- which has to be an object, because the engine reads an array by position. An anonymous request has a key of that zap
  -- alone, which is no sender
  arrayMap((bolt11, description, p, e, sender) -> (
      if(bolt11 = lower(bolt11) OR bolt11 = upper(bolt11), lower(bolt11), ''),
      length(bolt11) - position(reverse(bolt11), '1') + 1,
      JSONExtract(if(match(description, '^\\s*\\{'), description, ''),
                  'Tuple(kind String, pubkey String, tags Array(Array(String)))'),
      p, e, sender), receipt_1) AS receipt_2,
  arrayMap((invoice, head, request, p, e, sender) -> (
      invoice, head, extractGroups(substring(invoice, 1, head), '^lnbc([1-9][0-9]{0,19})([munp]?)1$'),
      request.1 = '9734', first_of(request.3, 'p'), arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'amount', request.3)),
      p, e, multiIf(request.1 != '9734', sender, arrayExists(t -> t[1] = 'anon', request.3), '', sender = '', key_of(request.2),
                    sender)), receipt_2) AS receipt_3,
  -- the amount in tenths of a millisatoshi, the unit p
  arrayMap((invoice, head, amount, is_request, request_p, request_amounts, p, e, sender) -> (
      invoice, head,
      toUInt128OrZero(amount[1])
        * transform(amount[2], ['', 'm', 'u', 'n'], [1000000000000, 1000000000, 1000000, 1000], 1),
      is_request AND p != '' AND request_p = p, request_amounts, p, e, sender), receipt_3) AS receipt_4,
  -- in millisatoshi, at most 21,000,000 BTC; 0: no valid amount
  arrayMap((invoice, head, tenths, matches, request_amounts, p, e, sender) -> (
      invoice, head, if(tenths % 10 = 0 AND tenths <= 21000000000000000000, toUInt64(intDiv(tenths, 10)), 0),
      matches, request_amounts, p, e, sender), receipt_4) AS receipt_5
SELECT kind, pubkey, created_at, id, content_len, level,
       if({bodies:Bool} AND kind IN (5, 62), tags, []),
       arrayFirst(t -> t[1] = 'd', if({bodies:Bool} AND kind BETWEEN 30000 AND 39999, tags, []))[2],
       if(level = 'meta', [], arrayConcat(
     -- the facets of the tags
     if(NOT {facets:Bool} OR kind IN one_time_kinds OR has({restricted:Array(UInt16)}, kind), [], arrayDistinct(arrayConcat(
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
         arrayMap(t -> concat('q', unhex(t[2])), arraySlice(
           arrayFilter(t -> t[1] = 'q' AND kind IN (1, 1111), refs), 1, 100)))),
       if(kind = 1984, arrayMap(t -> ('reported', unhex(t[2])), arrayFilter(
            t -> t[1] = 'p' AND length(t) >= 2 AND match(t[2], '^[0-9a-f]{64}$') AND unhex(t[2]) != pubkey, tags)), [])))),
     -- the facets of the content
     if({content:Bool} AND level = 'full', arrayConcat(
       if(kind = 7, [('reaction', multiIf(content IN ('+', ''), '+', content = '-', '-',
            startsWith(content, ':') AND endsWith(content, ':'), 'custom', lengthUTF8(content) <= 8, 'short', 'other'))], []),
       if(kind != 7 AND position(content, 'nsec1') > 0 AND match(content, 'nsec1[02-9ac-hj-np-z]{58}'), [('nsec', 'form')], [])),
       []))),
       arrayMap((invoice, head, msat, matches, request_amounts, p, e, sender) -> (
         multiIf(msat = 0 OR NOT matches OR arrayExists(a -> a != toString(msat), request_amounts), 'invalid',
                 msat > 1000000000, 'implausible', sender = p, 'self', lower(hex(pubkey)) = p, 'receiver_signed', 'counts'),
         msat,
         toFixedString(concat(substring(invoice, head + 1, 7), substring(SHA256(invoice), 1, 9)), 16),
         arrayMap(t -> (t.1, toFixedString(unhex(t.2), 32)),
                  arrayFilter(t -> t.2 != '', [('p', p), ('e', e), ('P', sender)]))), receipt_5) AS receipt,
       ver, ins
FROM {events:Identifier}
WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
  AND pubkey BETWEEN unhex({p:String}) AND unhex({q:String}) AND ins BETWEEN {d1:UInt16} AND {d2:UInt16}
  AND (empty({kinds:Array(UInt16)}) OR kind IN {kinds:Array(UInt16)})
  AND if(NOT {facets:Bool}, true,
         if({content:Bool}, kind IN (0, 1, 7, 42, 1111, 30023), kind NOT IN (0, 1, 7, 42, 1111, 30023)))
-- Every expression holds a copy of its block, and one granule of 1,024 events with long tags is 100 MB and more. With the
-- query condition cache the engine reads no block smaller than a granule. {block}: the events of a block, {gathered}: the
-- rows of a part; both fewer after a send that found too little memory (docs/spec/statistics.md#tag-blocks).
SETTINGS max_block_size = {block:UInt64}, min_insert_block_size_rows = {gathered:UInt64}, use_query_condition_cache = 0
