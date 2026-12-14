Title: collect asks the live gap from W − 120 s after a restart
Type: Task
Labels: critical
Milestone: v0.1
Lane: collect
Depends on: store-w-read

**Goal.** After a restart, every relay asks its live gap as `req` from W − 120 s (start step 6), and a first start asks no gap.

**Context.** This issue takes over #1149 (leftover of #508), which stopped: lane `collect` cannot read W. `docs/spec/collect.md#start-stop-crash`, start step 6; `docs/spec/collect.md#live`, "Recovery after a gap". `net::actor::spawn` takes `gap_from_ms` and asks one `REQ` with `since` = that time − 120 s; `collect::run` passes `None` (`crates/bigbrotr/src/collect/mod.rs`). The read: `Store::w_ms` (#store-w-read). An epoch sealed before the admission stage sent a W has `w` 0 (`crates/store/src/chain.rs`), so a database can hold `batch` rows and a W of 0: no live row was ever confirmed, and a gap from 0 would ask the whole history of every relay. The process tests of the role: `crates/bigbrotr/tests/collect.rs`, in lane `collect` from this plan.

**Design.** `collect::start` reads `Store::w_ms` once, after the repair of step 3, and `run` passes it as `gap_from_ms` to every actor; `None` and 0 both give `None`. Out of scope: the `pinned` time of a relay and the gap after a live pause (v0.2, #595 and #588); the dedupe of the copies that the gap repeats (v0.2, #521).

**Acceptance**
- [ ] `collect::restart_asks_gap_from_w`: events pushed while collect is stopped are in the record as `req` sightings after the restart, and each replay relay got one `REQ` with `since` = W − 120 s, W read by SQL in the test before the restart
- [ ] `collect::first_start_asks_no_gap`: on a new database, and on a database whose `batch` rows all have `w` 0, each replay relay gets the live `REQ` and no `REQ` with `since`
- [ ] `collect::gap_session_covers_the_gap`: the `req` session of the gap ends `ok` with the window from W − 120 s to the time of its request, and after a clean stop `doctor --json` has every invariant 0
