Title: The load report counts an OOM kill of a main process that a restart follows
Type: Task
Labels: correctness
Milestone: v0.2
Lane: measure
Depends on: #518, #604

**Goal.** The `oom_kill` of each container in `report.json` counts each OOM kill of the run once: 1 after a kill of the main process that a restart follows, 0 after a start that the harness made (row 4).

**Context.** The harness of #518 (`crates/replay/src/loadtest/mod.rs`, the `oom` closure) writes the largest cgroup sample of `oom_kill`. After an OOM kill of the main process and a policy start, the new cgroup reads `oom_kill 0`: the run writes 0 and the held-out scripts pass it. The other marks are short or late (measured, `docs/spec/code.md#load-report`). Row 4 (#604) stops and starts ClickHouse: a count of every start fails a clean v0.2 exit; `--quick` does not run row 4.

**Design.** The count of that section, with its sample at `ended_ms` and its second cgroup read, as a pure function of the samples, the starts that the steps made and the followed `oom` events. A step stops and starts a container only through one harness function; row 4 calls it. A follower that ends before `ended_ms` fails the run with its reason. Out of scope: the held-out scripts (the owner's, #1368).

**Acceptance**
- [ ] `loadtest::oom_kill_counts_a_restarted_main_process`: a throwaway container (an image on the host, `--memory 32m`, `--restart on-failure`) whose main process allocates past the limit on its first start only gets `oom_kill` 1; so do a `docker restart` and a stop and start that no step made; a container that runs on gets 0
- [ ] `loadtest::oom_kill_counts_one_kill_once`, on given samples, starts and events: 1 for a main kill that a policy start follows, with and without a sample of `oom_kill 1` in the killed start; 1 with no event, no next start and, at the sample of `ended_ms`, no cgroup or the state `restarting`; 1 when that sample reads no cgroup, then a new policy start `running`, and the second read gives 0; 2 when it fails too; 2 for a child kill and then a main kill in one start, both on the stream
- [ ] `loadtest::oom_kill_counts_a_child_kill`: an OOM kill of a child process in such a container gets 1, with no new start
- [ ] `loadtest::oom_kill_skips_a_start_the_harness_made`: a stop and start of a throwaway container through the function of row 4 gives 0; the same outside it gives 1
- [ ] `tests/load/run --quick` writes `oom_kill` 0 for collect and ClickHouse on a clean run; the output is in the PR body
