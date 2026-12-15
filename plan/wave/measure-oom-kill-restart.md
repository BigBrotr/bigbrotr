Title: The load report counts an OOM kill of a main process that a restart follows
Type: Task
Labels: correctness
Milestone: v0.2
Lane: measure
Depends on: #518, #604

**Goal.** The `oom_kill` of each container in `report.json` is above 0 when the main process of collect or ClickHouse was OOM-killed during the run and started again, and 0 after a start that the harness made itself (row 4).

**Context.** The harness of #518 (branch `518-loadtest-harness`, `crates/replay/src/loadtest/mod.rs`, the `oom` closure) writes the largest sample of `oom_kill` in the cgroup `memory.events`. After an OOM kill of the main process and a start by the restart policy, the cgroup of the new start reads `oom_kill 0`, and Docker sets `RestartCount` to 0 on a stop and start (measured on Docker 29.10.1, #1368). So a run with such a kill writes `oom_kill 0`, and the held-out load scripts pass it. The daemon keeps only its last 256 events (about 23 s here), so the stream is followed, not read at the end. Row 4 (#604) stops and starts ClickHouse: a count of every start fails the v0.2 exit on a clean build, and `--quick` does not run row 4. The count is defined in `docs/spec/code.md#load-report`.

**Design.** As `docs/spec/code.md#load-report` says, per container, the larger of two counts, so one kill counts once: the followed `oom` events (filtered to `event=oom` and the container); and, per start (raw `State.StartedAt`), the largest cgroup `oom_kill` of that start, plus each start that no step made. A step stops and starts a container only through one harness function, which records each start it makes; row 4 calls it. A follower that ends before `ended_ms` makes the run fail with its reason, never a count of 0. Out of scope: the held-out scripts (`tests/acceptance/`, the owner's, #1368).

**Acceptance**
- [ ] `loadtest::oom_kill_counts_a_restarted_main_process`: a throwaway container (an image already on the host, `--memory 32m`, `--restart on-failure`) whose main process allocates past the limit gets `oom_kill` 1; so do a `docker restart` and a stop and start that no step made; a container that runs on gets 0
- [ ] `loadtest::oom_kill_counts_a_child_kill`: an OOM kill of a child process in the same kind of container gets 1, with no new start
- [ ] `loadtest::oom_kill_skips_a_start_the_harness_made`: a stop and start of a throwaway container through the function that row 4 uses to stop and start ClickHouse gives 0; the same stop and start outside it gives 1
- [ ] `tests/load/run --quick` writes `oom_kill` 0 for collect and ClickHouse on a clean run; the output is in the PR body
