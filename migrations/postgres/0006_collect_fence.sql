-- online
-- The token of the collect fence (docs/spec/collect.md#collect-fence): one row, written here once; the first take of
-- the collect lock by each writer of collect and a prune that removes events replace the token. The DDL is the one of
-- docs/spec/data.md#postgresql. No role and no grant: the one role bigbrotr owns it (docs/spec/code.md#isolation).

CREATE TABLE collect_fence (             -- v0.3: one row, written by migrate (id 1, ON CONFLICT DO NOTHING); the first take of the collect lock by each writer, and a prune that removes events before it reads the collect lock, replace the token (collect.md#collect-fence)
  id       smallint PRIMARY KEY CHECK (id = 1),
  token    uuid NOT NULL DEFAULT gen_random_uuid()  -- no secret: it opens nothing; a writer of collect that takes its lock again and finds another token exits 1
);

INSERT INTO collect_fence (id) VALUES (1) ON CONFLICT DO NOTHING;
