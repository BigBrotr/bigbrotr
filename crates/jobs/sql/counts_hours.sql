-- How many rows of touched each hour of created_at has, by its first second.
SELECT intDiv(created_at, 3600) * 3600 AS hour, count() AS n FROM touched WHERE number = {number:UInt32} GROUP BY hour ORDER BY hour
