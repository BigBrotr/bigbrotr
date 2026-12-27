-- How much the record has of the addresses of map_part (docs/spec/statistics.md#moved): these addresses, those that were
-- an alias, their rows of sightings, the authors with a relay list that names one, their history sessions, their rows of
-- samples, and what takes a copy away: what an audit found on them, and the requests to vanish that name one.
SELECT assumeNotNull((SELECT count() FROM map_part)) AS addresses,
       assumeNotNull((SELECT count() FROM map_part WHERE was != relay)) AS parted,
       assumeNotNull((SELECT count() FROM sightings WHERE relay IN (SELECT relay FROM map_part))) AS sightings,
       assumeNotNull((SELECT uniqExact(pubkey) FROM write_relay_span
                      WHERE url IN (SELECT url FROM relays WHERE id IN (SELECT relay FROM map_part)))) AS authors,
       assumeNotNull((SELECT count() FROM sessions
                      WHERE relay IN (SELECT relay FROM map_part) AND method IN ('req', 'neg')
                        AND status != 'open')) AS sessions,
       assumeNotNull((SELECT count() FROM samples WHERE relay IN (SELECT relay FROM map_part))) AS samples,
       assumeNotNull((SELECT count() FROM transitions WHERE relay IN (SELECT relay FROM map_part))
                     + (SELECT count() FROM retention WHERE relay IN (SELECT relay FROM map_part))
                     + (SELECT count() FROM deletion
                        WHERE tk = 'v' AND hasAny(splitByChar(' ', scope),
                          (SELECT groupUniqArray(url) FROM relays WHERE id IN (SELECT relay FROM map_part))))) AS audits
