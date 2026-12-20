-- online
-- The status row of each role but collect (docs/spec/flow.md#alerts, docs/spec/api.md#res-status): census, serve and
-- maintain each upsert their one row at each 10 s tick, so `RoleDown` judges a role that stopped and `status` reads
-- every role from PostgreSQL. The row of collect is `governor`. The DDL is the one of docs/spec/data.md#postgresql. No
-- role and no grant: the one role bigbrotr owns it (docs/spec/code.md#isolation).

CREATE TABLE role_status (               -- v0.3: one row per role but collect, upserted at each 10 s tick of the role; the status row of collect is governor (flow.md#status)
  role   text PRIMARY KEY CHECK (role IN ('census', 'serve', 'maintain')),
  at     timestamptz NOT NULL,           -- the heartbeat: the time of the last tick of the role
  state  text NOT NULL CHECK (state IN ('running', 'idle', 'stopped')),  -- never 'stale': a reader judges that from at
  since  timestamptz NOT NULL,           -- the start of this run of the role: since_ms of api.md#res-status
  fields jsonb NOT NULL CHECK (jsonb_typeof(fields) = 'object')  -- the fields of the role in bigbrotr.status/1 (api.md#res-status) but state, since_ms and heartbeat_age_s: that document versions them
);
