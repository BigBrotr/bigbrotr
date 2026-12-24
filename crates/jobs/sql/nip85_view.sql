-- The view that the service key {service_key} signs: with the secret it gives the key again
-- (docs/spec/nip85.md#service-key).
SELECT algorithm, seeds_hash
FROM rank_runs
WHERE service_key = unhex({service_key:String})
LIMIT 1
