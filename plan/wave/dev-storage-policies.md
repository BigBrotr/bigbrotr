Title: The dev ClickHouse has the storage policies record and derived, and no checkout recreates the shared engines
Type: Task
Milestone: v0.1
Lane: deploy
Locks: docs

**Goal.** `compose.yaml` gives the development ClickHouse the storage policies `record` and `derived` on its one disk, the running engine has them, and a start from any checkout leaves the running engines as they are.

**Context.** Every v0.1 table of `docs/spec/data.md` names `storage_policy = 'record'` or `'derived'` (`#conventions`). The dev ClickHouse has only `default`, so that DDL fails with code 478 (finding line on #941; #505 stopped on it). Hosted CI and staging (#512) start from the same `compose.yaml`. Measured (`DECISIONS.md`, "The development ClickHouse"):
- An inline `configs` entry (`content:`, target `/etc/clickhouse-server/config.d/storage.xml`) is copied into the container: no path of a checkout is bound, and the image's own files stay.
- `up --no-recreate` (the gate) leaves a running container as it is; a plain `up` recreates it in 6 s and keeps the volume.
- A server whose configuration lacks a policy of a stored table does not start (exit 222): a plain `up` from an older checkout stops the shared engine.

**Design.** In `compose.yaml`: a top-level `configs` entry with the two policies, each one volume on the disk `default`, and its line on the `clickhouse` service. The header of `compose.yaml`, the set-up row of `AGENTS.md` and the quick start of `README.md` say `docker compose up -d --wait --no-recreate clickhouse postgres`; the header adds the rule for a changed service and the repair command of `docs/spec/code.md#isolation`. Then recreate the running engine once from the branch: `docker compose up -d --wait clickhouse`. Out of scope: an installation's `config.d` (v0.3).

**Acceptance**
- [ ] On the running dev engine `curl -s 'http://bigbrotr:bigbrotr@127.0.0.1:18123/' --data-binary 'SELECT policy_name FROM system.storage_policies ORDER BY 1'` prints `default`, `derived`, `record`, and `docker inspect bigbrotr-dev-clickhouse-1 --format '{{len .Mounts}}'` prints `1`
- [ ] On that engine, in a database `t_<unix>_<random>` that the check drops: a `MergeTree` table with `fsync_after_insert = 1, storage_policy = 'record'` and one with `storage_policy = 'derived'` are created, and one insert into each reads back
- [ ] A second project from the same `compose.yaml` with other host ports (`ports: !override` in a file under `/work/scratch`) lists the three policies; after a plain `up` from a copy without the entry it lists one; the repair command, fed the new file, brings back three; `docker compose -p <that project> down -v` removes it
- [ ] `grep -c -- '--no-recreate' AGENTS.md README.md compose.yaml` prints at least `1` for each file, and `tools/profile --check --offline` passes
