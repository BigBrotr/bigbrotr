Title: bigbrotr health collect says when collect is ready
Type: Task
Labels: critical
Milestone: v0.1
Lane: collect, app
Depends on: store-w-read

Replaces: #1148

**Goal.** `bigbrotr health collect` exits 0 when collect is ready and 1 with one line on stderr when it is not: the Compose healthcheck of collect at v0.1.

**Context.** Leftover of #508; #1181 waits for #1148. #1148 stopped: the command needs a store read of W, and `crates/bigbrotr` may hold no engine client. `docs/spec/cli.md#short-commands`: at v0.1 `health collect` reads the two engines and the newest `batch` row directly; nothing when ready, one line with the reason on stderr when not; exit 1 when not ready or not reachable. Ready: `docs/spec/collect.md#start-stop-crash` ("the last epoch was acknowledged in the last 30 s"). The read: `Store::w_ms` (#store-w-read). The chain commits an epoch every 2 s, and the admission stage moves W forward also with no event (`crates/bigbrotr/src/collect/admit.rs`), so the W of a running collect is a few seconds old. W is a time of collect's clock, and the healthcheck runs in the container of collect.

**Design.** The `Health` variant of the clap root with the role as its argument (lane `app`), and `collect::health`: `Store::connect`, then `Store::w_ms`; ready when W is at most 30 s before the clock of the host. An engine that does not answer is "not reachable", with no retry: Compose runs the check again. Out of scope: `/readyz` and the other roles (v0.2, v0.3); the healthcheck line of `compose.yaml` (#1181).

**Acceptance**
- [ ] `collect::health_ready_once_an_epoch_has_w`: beside a running `bigbrotr collect` on replay relays, `bigbrotr health collect` exits 0 with nothing on stdout and stderr once a `batch` row has a `w` of the last 30 s; before that row it exits 1
- [ ] `collect::health_old_w_is_not_ready`: with no collect, a `batch` row whose `w` is 31 s old, inserted by SQL in the test, gives exit 1 and one stderr line with the age; no `batch` row gives exit 1 and one line (no wait in the test)
- [ ] `collect::health_engine_down_is_not_ready`: a PostgreSQL URL on a closed port gives exit 1 and one stderr line that names the engine, after one try
- [ ] `bigbrotr health nosuch` exits 2 with the usage error of the command tree
