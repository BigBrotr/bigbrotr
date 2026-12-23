-- The events that a JSONL folder leaves out, by level: only a `full` row is a signed event.
SELECT level, count() AS rows
FROM (
{{rows}}
)
WHERE level != 'full'
GROUP BY level
ORDER BY level
