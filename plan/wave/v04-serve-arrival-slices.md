Title: The arrival walk reads by_arrival in slices of epochs inside the budget, so a walk from the start of the data works at any size
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: #685, v04-serve-list-slices

**Goal.** `order=arrival` reads the epochs after its cursor in slices inside the budget, so a walk from the start of a large archive, or with a rare match, gets every row once and reaches the end.

**Context.** `docs/spec/api.md#arrival` (`next`, "Slices of epochs", "A page can be short"), `#read-paths` ("Slices"). The filter is no part of the `by_arrival` key: the next match can cost more than one budget. A rebuild gives a day one epoch (#2011). Walk: `query::arrival::walk` (#685); slicer: #v04-serve-list-slices.

**Design.** The walk calls the slicer with a position (epoch, `id8`) for `created_at`, up to the last epoch acknowledged at its start. `next` is that position: the last row whose body was read, returned or not, or the end of a slice with no row left. Unmoved before the end of the data: `422`; at the end: the cursor sent. A body filter reads batches of up to 500 rows; a cut batch ends at a whole (epoch, `id8`) group. Hostile, race and restricted cases: two ids with one `id8` in an epoch; an epoch acknowledged during the walk; no time left. Out of scope: the archive relay (v0.9).

Fixture A: 50,000 events of one author in 500 epochs, `created_at` rising with the epoch, one part a table.

**Acceptance**
- [ ] `arrival::sliced_from_start`: on A with a budget of 20,000 rows and pages of 500, a walk from no cursor gives every id once in the order (epoch, id), each request inside the budget
- [ ] `arrival::quiet_kind_never_stops`, `arrival::body_filter_moves`: on A with that budget, a kind of the first and last epochs only, and a tag of the 250th and last epochs only, each give their 200 rows once in order; no request gives `422`; each page before the end moves `next`; a time budget of zero gives `422`
- [ ] `arrival::end_of_data` passes with that budget: at the end `items` is empty and `next` is the cursor sent; one epoch later the same cursor gives its rows; a cursor above the last epoch gives `400 cursor-filter-mismatch`
- [ ] `arrival::one_large_epoch`: 50,000 rows in one epoch, 50 of kind 7, budget 20,000: a walk of kind 7 with pages of 5 gives the 50 rows once, each request inside the budget
- [ ] `arrival::bodies_are_halved`: 98,000 events of 20,000 authors in 980 epochs, budget 50,000, pages of 100 (bodies about 60,000): ten short pages follow with no gap
