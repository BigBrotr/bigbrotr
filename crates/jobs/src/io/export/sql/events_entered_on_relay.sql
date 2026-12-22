-- An event is a row of the relay from the later of two days: its own and the first of a sighting there. So the folder
-- of a cut and the one of the next `--after` hold it once.
  e.ins <= {as_of:UInt16}
  AND e.id IN (SELECT id FROM sightings
               WHERE relay IN (SELECT id FROM relays
                               WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32})
                 AND created_at BETWEEN {from:UInt64} AND {to:UInt64} AND ins <= {as_of:UInt16})
  AND (e.ins >= {first_ins:UInt16}
       OR e.id NOT IN (SELECT id FROM sightings
                       WHERE relay IN (SELECT id FROM relays
                                       WHERE dictGetOrDefault('canon', 'canonical', toUInt64(id), id) = {relay:UInt32})
                         AND created_at BETWEEN {from:UInt64} AND {to:UInt64} AND ins < {first_ins:UInt16}))
