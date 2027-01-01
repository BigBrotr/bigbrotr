-- How many rows of touched each hour of created_at has, by its first second. All that is later than 2106 is in one hour, as anybody can sign
-- events of any time.
SELECT least(intDiv(created_at, 3600), 1193046) * 3600 AS hour, count() AS n FROM touched WHERE number = {number:UInt32} GROUP BY hour ORDER BY hour
