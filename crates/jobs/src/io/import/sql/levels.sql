-- The events of a loaded file by kind and by the size of their content, which decides only against one limit: 0, 1 for
-- a content up to `{{limit}}` bytes, or one byte over it.
SELECT toUInt16(kind) AS k, if(bytes > {{limit}}, {{limit}} + 1, least(bytes, 1)) AS b, count()
FROM rows
WHERE kind >= 0 AND bytes <= {{max}}
GROUP BY k, b
