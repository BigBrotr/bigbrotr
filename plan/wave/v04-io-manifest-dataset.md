Title: The export manifest describes a dataset: one time form, the cut as a date, vantage and coverage, licence, cite, the columns, a README and one checksum
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #691, #712

**Goal.** A stranger who opens an export folder knows what it is, who made it and from where, what it covers, how to open it and how to cite it, from the files of the folder alone.

**Context.** `docs/spec/data.md#export` (the one example of `MANIFEST.json`; the rules on the cut, the time form, `source`, `coverage`, "The manifest describes a dataset", `README.md`, one checksum), `docs/spec/api.md#export`, `#names` (the row of the manifest). #691 fixes a manifest with `ins_max` as a day number, `created` as RFC 3339 text, `schema_version`, `filter.ins_after`, `blake3`, and no `README.md`; the files of #712 have the columns `ins`, `src`, `relay_url`, `deleted`. The source and its signature are their own issue ("The export manifest names its source …"): this one adds `vantage` and `networks` to `source`, and `coverage`.

**Design.** The manifest schema and the golden folder change: `created_ms`; `schema`; `cut {as_of (a date), as_of_ms, canon, imports, after, base_sha256}`; `filter` as the filter of the query core; `collect[].from_ms`, `to_ms`; `source.vantage` (from the newest `rounds` row, `null` when empty or turned off) and `source.networks`; `coverage {sessions {ok, other}, months}`; `licence` (from `[identity] licence`, an SPDX word, `null` when unset; a new key of `docs/spec/config.md#identity`); `cite`; `tables.<table>.columns` (name, Parquet type, the column comment); `sha256` only, with `SHA256SUMS` listing every file but the manifest and itself. The files have the columns of the views: `insert_day` as `DATE`, `import_id`, `relay` and `url`, `deletion_requested`, `vanish_requested`. `README.md` is rendered from the manifest by one template. Ordinary cases: no name and no licence set; a folder of `--after` (its `after` and `base_sha256`); a filter with a relay. Out of scope: `--public` (#v04-io-export-public); `stats/` and `views.sql` over folders (#v04-io-folder-views-stats).

**Acceptance**
- [ ] `io::golden_manifest_validates`: the golden manifest validates against the changed schema, `sha256sum -c SHA256SUMS` passes, and a manifest with `ins_max`, `created` or `blake3` fails the schema
- [ ] `export::manifest_is_a_dataset`: on a fixture record, `coverage` equals the test's own SQL over `sessions`, `columns` of each table equals the Parquet schema that DuckDB reads from its files, and `cite` holds the source, the filter and "as of insert day" with `cut.as_of`
- [ ] `export::readme_from_manifest`: `README.md` names the source, the cut, the filter and the licence of the manifest, its three queries run in DuckDB after `views.sql`, and it holds no path of the machine
- [ ] `export::byte_identical` holds with the new files: two exports of one cut give equal `SHA256SUMS`
