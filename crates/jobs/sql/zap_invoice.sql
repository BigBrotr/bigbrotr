-- The receipt that counts of each invoice (docs/spec/statistics.md#zap-month), from day_new: the first valid one, by
-- its insert day, then created_at, then id. A row for each valid receipt: the engine keeps the lowest of an invoice, and
-- no grouping holds the invoices of a day.
INSERT INTO zap_invoice_next
SELECT r.invoice, (fi, created_at, toFixedString(substring(id, 1, 8), 8))
FROM day_new
ARRAY JOIN receipt AS r
WHERE kind = 9735 AND readded = 0 AND r.class != 'invalid'
