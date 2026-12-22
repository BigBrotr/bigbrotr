Title: The arrival walk reads by_arrival in slices of epochs inside the budget, so a walk from the start of the data works at any size
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: #685, v04-serve-list-slices

**Goal.** `order=arrival` reads the epochs after its cursor in slices whose estimates fit the budget, oldest first, so a client that starts at the beginning of a large archive gets its first page and every later one, and no request reads more than its budget.

**Context.** `docs/spec/api.md#arrival` (the bullet on slices of epochs: the rest up to the last acknowledged epoch when it fits, else 1,800 epochs, doubling, halved down to one epoch; an empty slice is no end), `#read-paths` ("Slices"). The filter's kinds and other fields are no part of the `by_arrival` key `(epoch, id8, kind, created_at, pk4)` (`docs/spec/data.md#locators`), so a walk with no cursor selects every row of every epoch, and the engine refuses its first page past the row limit of the user (`DECISIONS.md`, the row "A list read of the query core walks its key range in slices"). #685 builds the walk (`query::arrival::walk`); the slicer is #v04-serve-list-slices.

**Design.** The walk calls the slicer with an epoch bound in place of a `created_at` bound, oldest first, and stops at the last acknowledged epoch of `batch`; only there is the page empty with its `next`. Hostile, race and restricted cases: an epoch acknowledged during the walk (read only once acknowledged, as #685); one epoch with more rows than the budget (`422`); a cursor at the last epoch (one statement). Out of scope: the live tail of the archive relay (v0.9).

**Acceptance**
- [ ] `arrival::sliced_from_start`: 50,000 events in 500 epochs with a budget of 10,000 rows: a walk with no cursor gets the oldest page, equal to the direct query over `by_arrival` and `events`, and its pages up to the end give every id once; the estimates of each request add up to at most 10,000
- [ ] `arrival::end_of_data` passes with that budget and a filter of a kind that only the first and last epochs hold: the first page holds the rows of the first epoch, a later page those of the last, and at the end `items` is empty and `next` is not `null`
- [ ] `arrival::epoch_over_budget`: one epoch of 5,000 rows with a budget of 1,000 gives `422 query-too-broad`, and `system.query_log` holds no read for the request
