Title: views.sql reads a folder and its deltas as one, stats/ holds the statistics views, and a JSONL folder has the tree of a Parquet folder
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #712, #692, v04-io-manifest-dataset

**Goal.** A researcher reads an export and its `--after` deltas with the queries of the instance, finds every published number in the folder, and imports a JSONL folder with its sightings.

**Context.** `docs/spec/data.md#export` ("A folder and its deltas are read as one", "`stats/`", the JSONL tree and the line of a sightings file), `docs/spec/data.md#import` ("A folder is read as a folder"), `docs/spec/api.md#export`. Today `views.sql` reads its own folder, so the two folders of `export::after_is_a_delta` "together hold every row once" and nothing reads them together; the statistics are not in the folder; a JSONL export is `events-*.jsonl.zst` and one `sightings.jsonl.zst` with no `access` and no import number. The statistics views: #692.

**Design.** `views.sql` reads `read_parquet` over the DuckDB variable `folders` (default: its own folder). Over several folders `bb.event` gives one row per id at its richest level with its first `insert_day`, `bb.sighting` one row per key with its first time, and the marks are computed again from the kind 5 and kind 62 events of the folders. `export` writes `stats/<view>.parquet` for each statistics view of a count table at the cut (not the entity tables `author_kind`, `author_relay`, `current`, `follows`), and `views.sql` reads them under the view names. `--format jsonl` writes `events/month=…/part-NNNN.jsonl.zst` and `sightings/month=…/part-NNNN.jsonl.zst` with `access` and `import_id`; `import` reads such a folder as an export folder. Ordinary cases: one folder; a delta with no new row; a richer body in the delta; a folder with no statistics table yet. Out of scope: the manifest keys (#v04-io-manifest-dataset).

**Acceptance**
- [ ] `export::delta_reads_as_one`: an export, new rows (an old event that arrives late, a richer body, a deletion request), then `--after`; `bb.event` and `bb.sighting` over both folders in DuckDB equal the same views of the instance at the second cut, marks included
- [ ] `export::stats_files_equal_views`: each file of `stats/` read in DuckDB equals its `bb.*` view at the cut, and the reference analyses A01 to A08 still give equal results on the folder
- [ ] `export::jsonl_tree`: a JSONL export has the tree of the Parquet export, each line of a sightings file has the six keys, and every event line verifies
- [ ] `import::jsonl_folder_keeps_sightings`: the import of a JSONL folder writes each sighting on its relay with its method and access, as the import of the Parquet folder of the same cut does
