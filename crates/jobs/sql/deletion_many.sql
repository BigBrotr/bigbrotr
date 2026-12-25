-- Whether the insert days {d1} to {d} have more events than ids are asked for (docs/spec/statistics.md#deletion-log): a look
-- at every request then costs less than one for each event.
SELECT assumeNotNull((SELECT count() FROM events WHERE ins BETWEEN {d1:UInt16} AND {d:UInt16})
                     > (SELECT count() FROM deletion WHERE tk = 'e'))
