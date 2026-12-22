Title: The arrival walk reads by_arrival in slices of epochs inside the budget, so a walk from the start of the data works at any size
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: #685, v04-serve-list-slices

**Goal.** `order=arrival` reads the epochs after its cursor in slices inside the budget, and each request moves the cursor, so a client that starts at the beginning of a large archive, or follows a quiet author, gets every row once, and no walk stops before the end of the data.

**Context.** `docs/spec/api.md#arrival` (`next` is the position reached, "Slices of epochs", "A page can be short", the end of the data), `#read-paths` ("Slices"). The filter is no part of the `by_arrival` key (`docs/spec/data.md#locators`), so the way to the next match can cost more than one budget. A rebuild gives an insert day one epoch (#2011). The walk: `query::arrival::walk` (#685); the slicer: #v04-serve-list-slices.

**Design.** The walk calls the slicer with a position (epoch, `id8`) in place of `created_at`, up to the last epoch acknowledged at its start. It keeps one position, and `next` is that position: after the bodies of a batch of `by_arrival` rows are read, the last row of the batch, matched or not; when no row of a slice is left, the end of the slice (the end of an epoch has the id `ff…ff`); on a full page, its last row. When the rows or the time of the budget are used it returns the rows it has; before the end of the data a position that did not move is `422 query-too-broad`, never an empty page. `next` is the cursor sent only when that cursor is at the end of the last acknowledged epoch. A batch cut for its bodies ends at a whole (epoch, `id8`) group, as a batch does. With a field that only the body holds, a batch is 500 rows whatever the `limit`: on A with a tag filter and a budget of 20,000 a request moves 2,000 to 3,000 rows with batches of 500, and with batches of 7 it moves under 125, so 200 requests do not reach epoch 250 (measured). Hostile, race and restricted cases: an epoch acknowledged during the walk (left to the next request); an epoch over the budget; a cursor at the last epoch (empty page, same `next`); a slice whose bodies match nothing (the position moves by the bodies read); two ids with one `id8` in one epoch; a budget with no time (`422`). Out of scope: the archive relay (v0.9).

Fixture A: 50,000 events of one author in 500 epochs, `created_at` rising with the epoch, one part a table.

**Acceptance**
- [ ] `arrival::sliced_from_start`: on A with a budget of 20,000 rows and pages of 500, a walk from no cursor to the end gives every id once in the order (epoch, id); the estimates of each request add up to at most the budget (16,208 needed)
- [ ] `arrival::quiet_kind_never_stops`: on A with that budget and a kind that only the first and last epochs hold, no request gives `422`; an empty page has a `next` that moved; the 200 rows come once
- [ ] `arrival::end_of_data` passes with that budget: at the end `items` is empty and `next` is the cursor sent; after one more epoch the same cursor gives its rows
- [ ] `arrival::body_filter_moves`: on A with that budget, pages of 500 and a tag that only the events of epoch 250 and of the last epoch hold, a walk from no cursor gives the 200 rows once in order; no request gives `422`; each page before the end has a `next` that moved, the first one to a row inside the first slice (measured: 23 requests, 21 of them empty, at most 19,456 rows each); with a time budget of zero the first request gives `422 query-too-broad`
- [ ] `arrival::one_large_epoch`: 50,000 rows in one epoch, 50 of them of kind 7, budget 20,000: a walk of kind 7 with pages of 5 gives the 50 rows once, each request inside the budget
- [ ] `arrival::bodies_are_halved`: 98,000 events of 20,000 authors in 980 epochs, budget 50,000, pages of 100 (their bodies need about 60,000): ten short pages follow each other with no gap
