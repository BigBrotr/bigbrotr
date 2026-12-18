-- online
-- The clean-stop mark of collect (docs/spec/statistics.md#clean-stop): one row, written here once with `clean` false;
-- the chain of collect sets it when it ends normally, and the first take of the collect lock by each writer clears it.
-- The DDL is the one of docs/spec/data.md#postgresql. No role and no grant: the one role bigbrotr owns it
-- (docs/spec/code.md#isolation).

CREATE TABLE collect_stop (              -- v0.3: one row, written by migrate (id 1, ON CONFLICT DO NOTHING); the clean-stop mark that the day closure reads (statistics.md#clean-stop)
  id       smallint PRIMARY KEY CHECK (id = 1),
  clean    boolean NOT NULL DEFAULT false   -- true only after a clean stop: the chain of collect sets it when it ends normally; the first take of the collect lock by a writer clears it
);

INSERT INTO collect_stop (id) VALUES (1) ON CONFLICT DO NOTHING;
