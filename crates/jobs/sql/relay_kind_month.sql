-- Which kinds a relay has, by month: ever, still now, and given without a login.
INSERT INTO relay_kind_month (number, relay_id, month, kind, events, held, open)
SELECT number, m.relay_id AS relay_id, month, kind, sum(m.sign) AS events, sum(m.sign * m.held) AS held, sum(m.sign * m.open) AS open
FROM changed ARRAY JOIN moves AS m
WHERE number = {number:UInt32}
GROUP BY number, relay_id, month, kind
