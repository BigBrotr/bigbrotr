Title: The load report counts an OOM kill of a main process that a restart follows
Type: Task
Labels: correctness
Milestone: v0.2
Lane: measure
Depends on: #518

**Goal.** The `oom_kill` of each container in `report.json` is above 0 when the main process of collect or ClickHouse was OOM-killed during the run and started again.

**Context.** The harness of #518 (branch `518-loadtest-harness`, `crates/replay/src/loadtest/mod.rs`, the `oom` closure) writes the largest sample of `oom_kill` in the cgroup `memory.events`. After an OOM kill of the main process and a start by the restart policy, the cgroup of the new start reads `oom_kill 0`, and Docker sets `RestartCount` to 0 on a stop and start (measured on Docker 29.10.1, #1368). So a run with such a kill writes `oom_kill 0`, and `tests/acceptance/v0.2-loadtest.sh`, `v0.3-loadtest.sh` and `v0.3-smallmem.sh` pass it. The daemon keeps only its last 256 events; on the development host the health checks fill them in about 23 s (measured), so `docker events --since` at the end of a run sees almost none of it. The count is defined in `docs/spec/code.md#load-report`.

**Design.** As `docs/spec/code.md#load-report` says: per container, the `oom` events that the harness follows on the Docker event stream from `started_ms` to `ended_ms`; plus, per start of the container (its `State.StartedAt`), the largest `oom_kill` of the cgroup of that start; plus each start that no step of the harness made. A follower that ends before `ended_ms` makes the run fail with its reason, never a count of 0. Out of scope: the held-out scripts (`tests/acceptance/`, the owner's, #1368).

**Acceptance**
- [ ] `loadtest::oom_kill_counts_a_restarted_main_process`: a throwaway container (`--memory 32m`, `--restart on-failure`) whose main process allocates past the limit gets `oom_kill` of at least 1; so do a `docker restart` and a stop and start that no step made; a container that runs on gets 0
- [ ] `loadtest::oom_kill_counts_a_child_kill`: an OOM kill of a child process in the same kind of container gets at least 1, with no new start
- [ ] `tests/load/run --quick` writes `oom_kill` 0 for collect and ClickHouse on a clean run; the output is in the PR body
