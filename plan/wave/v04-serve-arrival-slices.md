Title: The arrival walk reads by_arrival in slices of epochs inside the budget, so a walk from the start of the data works at any size
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: #685, v04-serve-list-slices

**Goal.** `order=arrival` reads the epochs after its cursor in slices inside the budget, and each request moves the cursor, so a client that starts at the beginning of a large archive, or follows a quiet author, gets every row once and never stops at a `422`.

**Context.** `docs/spec/api.md#arrival` ("Slices of epochs", "A page can be short", the end of the data), `#read-paths` ("Slices"). The filter is no part of the `by_arrival` key (`docs/spec/data.md#locators`), so the way to the next match can cost more than one budget. A rebuild gives an insert day one epoch (#2011). The walk: `query::arrival::walk` (#685); the slicer: #v04-serve-list-slices.

**Design.** The walk calls the slicer with a position (epoch, `id8`) in place of `created_at`, up to the last epoch acknowledged at its start. When the budget is used it returns the rows it has and the end of the last slice read in full as `next`; at the end of an epoch its id is `ff…ff`. Hostile, race and restricted cases: an epoch acknowledged during the walk (left to the next request); an epoch over the budget; a cursor at the last epoch (empty page, same `next`). Out of scope: the archive relay (v0.9).

Fixture A: 50,000 events of one author in 500 epochs, `created_at` rising with the epoch, one part a table.

**Acceptance**
- [ ] `arrival::sliced_from_start`: on A with a budget of 20,000 rows and pages of 500, a walk from no cursor to the end gives every id once in the order (epoch, id); the estimates of each request add up to at most the budget (16,208 needed)
- [ ] `arrival::quiet_kind_never_stops`: on A with that budget and a kind that only the first and last epochs hold, no request gives `422`; an empty page has a `next` that moved; the 200 rows come once
- [ ] `arrival::end_of_data` passes with that budget: at the end `items` is empty and `next` is the cursor sent; after one more epoch the same cursor gives its rows
- [ ] `arrival::one_large_epoch`: 50,000 rows in one epoch, 50 of them of kind 7, budget 20,000: a walk of kind 7 with pages of 5 gives the 50 rows once, each request inside the budget
- [ ] `arrival::bodies_are_halved`: 98,000 events of 20,000 authors in 980 epochs, budget 50,000, pages of 100 (their bodies need about 60,000): ten short pages follow each other with no gap
