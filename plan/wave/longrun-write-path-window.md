Title: tools/longrun runs the write-path job as three runs of each option in turn, inside one 3 h window
Milestone: v0.3
Locks: process

**Goal.** One `tools/longrun add write-path` in the owner's quiet-host window runs each option of study #526 three times, so that the spread of one option is known before the gap between the options is read.

**Context.** The owner's run rule for #526 (comment of 2026-12-14): "one quiet-host window of 3 h: three runs per option on cores 16-23, no full gate". The job `write-path` of `tools/longrun` today is `gates/write-path/run A --minutes 30 && ... K ... && ... N ...`, once: three runs of about 34 min with the warm-up, and the `&&` lost K and N when A failed its final check (#1229). On the loaded host one option spread over 1,229 ms of p95 in 4 runs, more than the gap between the options (#526, the comment from #1303). The rest of the job stays: the cores 16-23 (`CPUS`, `gates/write-path/compose.yaml`), `PAUSE`, `STACK_KB`, `STUDY`, `REQUIRES`, the pattern `epochs (\d+)`.

**Design.** The command of the job: the options in turn, A K N A K N A K N, each `gates/write-path/run <option> --minutes 15` (estimate: about 20 min a run with the 2 min warm-up, the start of empty engines and the final checks, so 9 runs fit 3 h). A run that fails does not stop the runs after it; the job exits 1 when any run failed. Before and after each run the command appends one line with the UTC time, the option, `/proc/loadavg` and the `some` line of `/proc/pressure/cpu` to `$BB_SCRATCH/gates/write-path/load.txt` (`BB_SCRATCH` default `/work/scratch`), so the result shows that the host was quiet. `TIMEOUT` of the job: 3 h (10,800 s), the window. Out of scope: the harness (lane `gates`), when the window opens (the owner), the options.

**Acceptance**
- [ ] `tools/longrun --self-test`, case "write-path window": with a fake `gates/write-path/run` that logs its arguments, the job calls it 9 times, A K N A K N A K N, each with `--minutes 15`
- [ ] Same case: the fake exits 1 on its second call; the 7 calls after it still run, and the result line is `failed`
- [ ] Same case: `load.txt` has 18 lines, each with an option and the three load averages; `TIMEOUT["write-path"]` is 10,800; `tools/profile --check --offline` exits 0
