-- online
-- The token that ends every chain query id of collect (docs/spec/data.md#writer-stopped): one row, written once here
-- and never changed. The DDL is the one of docs/spec/data.md#postgresql. No role and no grant: the one role bigbrotr
-- owns it, and no ClickHouse user can read it (docs/spec/security.md#hostile-reader).

CREATE TABLE chain_token (               -- v0.2: one row, written once by migrate (id 1, ON CONFLICT DO NOTHING) and never changed: the end of every chain query id of collect (#writer-stopped)
  id       smallint PRIMARY KEY CHECK (id = 1),
  token    uuid NOT NULL DEFAULT gen_random_uuid()  -- 122 random bits of the engine; no ClickHouse user but collect can read it; never printed, logged or served
);

INSERT INTO chain_token (id) VALUES (1) ON CONFLICT DO NOTHING;
