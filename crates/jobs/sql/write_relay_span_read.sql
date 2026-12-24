-- Whether the author {author} (hex) declared the canonical relay {relay} as a write relay at the instant {at} of
-- created_at (docs/spec/statistics.md#write-relay-span): yes, no or unknown, with the reason of unknown. A URL counts
-- for the relay that the relay map gives it.
SELECT multiIf(countIf(url = '') = 0, 'no_list', max(tags_known) = 0, 'list_not_kept', '') AS reason,
       multiIf(reason != '', 'unknown', countIf(url != '') > 0, 'yes', 'no') AS declared
FROM write_relay_span FINAL
WHERE marker IN ('', 'write') AND pubkey = unhex({author:String}) AND t_from <= {at:UInt64} AND {at:UInt64} < t_to
  AND (url = '' OR url IN (
    SELECT url FROM relays WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32}))
