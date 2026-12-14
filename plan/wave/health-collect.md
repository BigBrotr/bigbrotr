Title: bigbrotr health collect says when collect is ready
Type: Task
Labels: critical
Milestone: v0.1
Lane: collect, app
Depends on: store-w-read

Replaces: #1148

**Goal.** `bigbrotr health collect` exits 0 when collect is ready and 1 with one line on stderr when it is not: the Compose healthcheck of collect at v0.1.

**Context.** Leftover of #508; #1181 waits for #1148, which stopped: the command needs a store read of W, and `crates/bigbrotr` may hold no engine client. `docs/spec/cli.md#short-commands`: at v0.1 `health collect` reads the two engines and the newest `batch` row; exit 1 when not ready or not reachable. Ready: `docs/spec/collect.md#start-stop-crash` ("the last epoch was acknowledged in the last 30 s"). A `batch` row has no time of its acknowledgement, so W stands for it: every 500 ms the admission stage moves W to 1 s before its clock, also with no event, but only while no report waits (`crates/bigbrotr/src/collect/admit.rs`). A collect whose reports wait for 30 s without a break reads "not ready" while its epochs are acknowledged: accepted for the 20 relays of v0.1; `/readyz` replaces the rule at v0.3. W is a time of collect's clock, and the healthcheck runs in its container.

**Design.** The `Health` variant of the clap root with the role as its argument (lane `app`), and `collect::health`: `Store::connect`, then `Store::w_ms` (#store-w-read); ready when W is at most 30 s before the clock of the host, by one pure function of W and a clock value. An engine that does not answer is "not reachable", with no retry: Compose runs the check again. Out of scope: `/readyz` and the other roles (v0.2, v0.3); the healthcheck line of `compose.yaml` (#1181).

**Acceptance**
- [ ] `collect::health_ready_once_an_epoch_has_w`: before collect starts, `bigbrotr health collect` exits 1; beside a running `bigbrotr collect` on replay relays the test calls it until it exits 0 with nothing on stdout and stderr
- [ ] `collect::health_old_w_is_not_ready`: the rule gives ready for a W 30,000 ms before the clock value and not ready for 30,001 ms (no clock in the test); with no collect, a `batch` row whose `w` is 31 s old, inserted by SQL, gives exit 1 and one stderr line with the age, and no `batch` row gives exit 1 and one line, with no wait
- [ ] `collect::health_engine_down_is_not_ready`: a PostgreSQL URL on a closed port gives exit 1 and one stderr line that names the engine, after one try
- [ ] `bigbrotr health nosuch` exits 2 with the usage error of the command tree
