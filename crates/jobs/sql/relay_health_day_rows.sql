-- The rows of one UTC day of relay_health_day, which the job sends (docs/spec/data.md#census-derived).
INSERT INTO relay_health_day
SELECT relay_url_id, day, answered + limited + failed + refused + unknown AS rounds, answered, limited, failed, refused, unknown,
       open_ok, read_ok, write_ok, open_p50_ms, read_p50_ms, state, health, unhex(doc) AS doc, unhex(doc_norm) AS doc_norm
FROM input('relay_url_id UInt32, day UInt16, answered UInt16, limited UInt16, failed UInt16, refused UInt16, unknown UInt16,
            open_ok UInt16, read_ok UInt16, write_ok UInt16, open_p50_ms Nullable(UInt32), read_p50_ms Nullable(UInt32),
            state String, health String, doc Nullable(String), doc_norm Nullable(String)')
