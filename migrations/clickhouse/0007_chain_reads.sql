-- online
-- The one column of system.processes that doctor reads in the collect service at v0.2: whether an insert with a chain
-- query id still runs (docs/spec/data.md#writer-stopped, docs/spec/cli.md#doctor). The column query_id only: user,
-- query and KILL QUERY stay refused (ACCESS_DENIED), and no other user gets it, because a chain id ends in the token
-- of chain_token. Safe to run again.

GRANT SELECT(query_id) ON system.processes TO collect;
