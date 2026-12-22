-- The first bytes of the authors with a current version of {kind}: the chunks of a table built whole from those
-- versions (docs/spec/statistics.md#follows).
SELECT DISTINCT reinterpretAsUInt8(substring(pubkey, 1, 1)) AS c FROM current WHERE kind = {kind:UInt16} ORDER BY c
