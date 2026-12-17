Title: Later: status reads config_hash, config_applied, generated_current, schema.clickhouse and the memory of clickhouse and postgres
Type: Task
Labels: later
Milestone: v0.3

`docs/spec/api.md#res-status` (plan PR #1546): these values of `bigbrotr.status/1` have no PostgreSQL source, since `config_log` and the ClickHouse ledger are in ClickHouse and no role reads the cgroup of an engine, so they stay `null`. Plan the row that carries them, or keep them `null` and fix the examples of `api.md` and `cli.md`.
