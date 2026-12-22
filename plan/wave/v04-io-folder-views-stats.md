Title: views.sql reads a folder and its deltas as one, and stats/ holds the statistics views of the per-period tables
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #712, #692, v04-io-manifest-dataset

**Goal.** A researcher reads an export and its `--after` deltas with the queries of the instance, and finds every published number in the folder.

**Context.** `docs/spec/data.md#export` ("The cut", "A folder and its deltas are read as one" with its two limits, "`stats/`"), `docs/spec/api.md#export` ("Incremental", "Statistics"). `views.sql` of #691 reads its own folder, so nothing reads the two folders of `export::after_is_a_delta` (#712) together; the statistics are not in the folder. The statistics views: #692. A delta selects by insert day (`docs/ARCHITECTURE.md`), so a body that became richer is in no delta.

**Design.** `views.sql` reads `read_parquet` over the DuckDB variable `folders` (default: its own folder). Over several folders `bb.event` gives one row per id with its first `insert_day`, and `bb.sighting` one row per key with its first time; a mark is true when a row has it or when a kind 5 or kind 62 event of the folders makes it so, and `expired` also by the `expiration` tag at the newest cut. `export` writes `stats/<view>.parquet` for each statistics view of a per-period table at the cut, for the whole installation: not a table that keeps only its last state (`overlap`), not the entity tables. `views.sql` reads them under the view names, from the folder with the newest `cut.as_of` only. The plan of an export whose filter has kinds and not 5 and 62 names the two kinds, and the README of a delta says its two limits. Ordinary cases: one folder; a delta with no new row. Out of scope: the manifest keys (#v04-io-manifest-dataset); `--public`.

**Acceptance**
- [ ] `export::delta_reads_as_one` (real engines): an export at noon; new rows on the same day and on the next (an old event that arrives late, a deletion request of an event of the first folder); `--after` once the next day is closed; `bb.event` and `bb.sighting` over both folders in DuckDB hold every row once and equal the views of the instance at the second cut, marks included
- [ ] `export::delta_limits_are_said`: a body that became richer after the first cut is not in the delta, a `--kinds 1` delta shows no later deletion, and the README of the delta says both
- [ ] `export::stats_files_equal_views`: each file of `stats/` read in DuckDB equals its `bb.*` view at the cut; there is no `overlap` file; over a folder and its delta a statistics view counts once; A01 to A08 give equal results on the folder
