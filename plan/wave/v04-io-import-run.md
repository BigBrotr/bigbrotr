Title: import loads an export folder or a JSONL dump through admission as one numbered run, through the store's import writer
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #691, #587, v04-store-canon-decisions, v04-store-import-writer, v04-store-go-ahead-alone

Replaces: #704

**Goal.** `bigbrotr import export <dir>` and `bigbrotr import jsonl <file> --source <name>` write another installation's rows or a dump as one numbered run, also with collect stopped, so that it can be counted apart and removed again.

**Context.** `docs/spec/data.md#import`: one `imports` row, every sighting with `src = N`; a folder brings its rows with their levels, each sighting on the address it names; a dump brings full events on the pseudo relay `import:<source>`; a new address enters with `discovered_source = 'import:<id>'`, `active` with an `open` in its last 30 days, else `dormant`, with the folder's alias decision (`alias_method = import`); a known address keeps its row and the report lists the conflict; a changed map triggers the reload at the end. `docs/spec/cli.md#import`: admission as collect, rejects to `rejects/`, exit 3 with invalid lines, every line in one counter. The rows go through `Store::import` (#v04-store-import-writer: job lock, import ids, `batch` rows, the pause for a prune, which settles the reservation of plan PR #1503 on #704). Each block waits for `store::governor::go_ahead` (#v04-store-go-ahead-alone).

**Design.** `jobs::io::import`. Every `full` row is verified; a `lean` or `meta` row is written as stated and counted "not verifiable". A richer row of a kind with a `done` `level_raise` mark adds 1 to its `late` with the block's `batch` row (`docs/spec/statistics.md#level-raise`). A run that exited 1 goes on from its checkpoint. Out of scope: `prune --import` (#720).

**Acceptance**
- [ ] `import::jsonl_counters`: new, known, skip-kind, bad-id and bad-signature lines: each in one counter, rejects in `rejects/`, exit 3, one import sighting per known event
- [ ] `import::never_local` (oracle): an import changes no local `first_seen`, adds nothing to `relay_span` times, and every written sighting has `src = N`, by the test's own SQL
- [ ] `import::addresses_and_aliases`: a new address takes the folder's state and alias decision (`alias_method = import`); a known one keeps its row, and the report lists the conflict
- [ ] `import::waits_and_syncs`: with `bulk = pause` and collect running no block starts; with collect stopped and no `governor` row the import runs; after the final sync the counts equal the manifest, and a second run says "nothing to do"
- [ ] `import::resumes_after_kill` (fault injection): a run killed between blocks, then run again, gives the rows of one clean run
- [ ] Part of `docs/EXIT.md#v0.4` rows 3 and 4: `lean` and `meta` rows of a folder import, counted "not verifiable"
