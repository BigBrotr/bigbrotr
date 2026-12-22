Title: The arrival walk reads by_arrival in slices of epochs inside the budget, so a walk from the start of the data works at any size
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: #685, v04-serve-list-slices, v04-serve-several-values

**Goal.** `order=arrival` reads the epochs after its cursor in slices, so a walk from the start, or with a rare match, gets every row once.

**Context.** `docs/spec/api.md#arrival` (`next`, "Slices of epochs", "A page can be short"). Walk: `query::arrival::walk` (#685); slicer: #v04-serve-list-slices.

**Design.** The walk calls the slicer with a position (epoch, `id8`) for `created_at`, up to the last epoch acknowledged at its start. `next` is that position: the last row the walk decided (body read; with `relay` also its sightings), returned or not, or the end of a slice with no row left. Unmoved before the end of the data: `422`; at the end: the cursor sent. A batch of up to 500 rows whose bodies or sightings do not fit is cut to its first half, at a whole (epoch, `id8`) group, down to one row. Hostile, race and restricted cases: two ids with one `id8` in an epoch; an epoch acknowledged during the walk; no time left.

Fixture A: 50,000 events of one author in 500 epochs, `created_at` rising with the epoch, one part a table.

**Acceptance**
- [ ] `arrival::sliced_from_start`: on A with a budget of 20,000 and pages of 500, a walk from no cursor gives every id once in the order (epoch, id), each request inside the budget
- [ ] `arrival::quiet_kind_never_stops`, `arrival::body_filter_moves`: on A with that budget, a kind of the first and last epochs only, and a tag of the 250th and last epochs only, each give their 200 rows once in order; no request gives `422`; each page before the end moves `next`; a time budget of zero gives `422`
- [ ] `arrival::end_of_data` passes with that budget: at the end `items` is empty and `next` is the cursor sent; one epoch later the same cursor gives its rows; a cursor above the last epoch gives `400 cursor-filter-mismatch` with its own `detail`
- [ ] `arrival::one_large_epoch`: 50,000 rows in one epoch (a rebuild, #2011), 50 of kind 7, budget 20,000: a walk of kind 7 with pages of 5 gives the 50 rows once, each request inside the budget
- [ ] `arrival::bodies_are_halved`: 98,000 events of 20,000 authors in 980 epochs, budget 50,000, pages of 100: ten short pages follow with no gap
- [ ] `arrival::relay_condition_moves`: on R of #v04-serve-several-values, 2,000 of its events in 4 epochs, budget 1,000,000, `relay` R, pages of 500: each row once in order, no `422`
