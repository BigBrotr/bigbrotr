Title: History asks every second before 2020 in one month, as partition 0 holds it, so a relay's history down to created_at 0 takes 85 windows, not 684
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect

**Goal.** The plan of `collect::scheduler` takes its months from the partitions of `docs/spec/data.md#partitions`: one month `[0, 2020-01-01)`, then UTC months (`docs/spec/collect.md#scheduler`, rule 2).

**Context.** `plan::month` gives calendar months, so with `since = "all"` a relay gets 684 windows down to 1970, while `store::writer::partition` and `Hot` count everything before 2020 as partition 0. The study #1422 (`DECISIONS.md`): 79 windows per relay at the corpus end, 0.99 M sessions over 12,492 relay URLs (8.47 M by calendar month), about 7 h after a fresh start, not 57 h.

**Design.** `plan::month(t)` is `[0, 1577836800)` for `t < 1577836800`, else the UTC month. `months`, the hot set, `free_around`, `fit_around` and `previous` follow it, so 2020-01's previous month is partition 0, as `cold::previous`. No new request, state or session kind. Out of scope: the refused points (#1415); partition 1 (from 2040): the range never reaches above the clock.

**Acceptance**
- [ ] `plan::partition_windows`: property, 10,000 `created_at` values in `[0, 2^33)` (0, 1577836799, 1577836800, 2020-02-29 among them): `month(t)` is `[0, 1577836800)` below 2020, else the month of the tests' own day count `month_start`; the partition of each window, by `store::writer::partition`'s rule written again in the test, is one value
- [ ] `plan::bottom_in_85_windows`: `since = 0`, clock 2026-12-15, one relay, each session closed `ok` at once: exactly 85 `History` steps, the last `[0, 1577836800)`, the union covers `[0, clock)`; `check_step` holds at every step (at most 4 hot months)
- [ ] `plan::overflow_edges`: hostile: `since` 1999-06-01 gives `[since, 1577836800)`; a depth limit at 2005-01-01 gives `[2005-01-01, 1577836800)`; a memory that fits 1/8 of partition 0's load cuts it into pieces inside it; a clock in 2020-01 holds partition 0 as the previous month and opens no third history month there
- [ ] `scheduler::overflow_window_covers`: a `paged` and a `nip77` replay relay, each with events at `created_at` 0, 946684800, 1577836799 and in the current month, `since = "all"`. Through `plan::next`, `Handle::history` and the store writer (as `neg::unserved_id_covers_window`), `sessions FINAL` hold one `ok` session of each relay on `[0, 1577836800)`, every replay id is in `events`, and no request of either relay asks a window that ends below 2020 but the pages and checks of that session (the replay request log)
