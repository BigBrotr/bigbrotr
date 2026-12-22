Title: The export manifest describes a dataset: its source and vantage, coverage, licence, cite, the columns, and a README
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io, app
Depends on: #691, #712, v04-app-identity-source

**Goal.** A stranger who opens an export folder knows what it is, who made it and from where, what it covers, and how to open and cite it, from the folder alone.

**Context.** `docs/spec/data.md#export` (the example of `MANIFEST.json`; "From where the source observed, and how much", "The manifest describes a dataset", "`README.md`"), `docs/spec/api.md#export` ("For a stranger"), `#cut` ("The cut names its source"). #691 fixes the schema with every key, and #712 writes the keys of the cut, the filter, the tables and the files. `config::source()`: #v04-app-identity-source. The signature and the import of the source: #2305, which depends on this issue.

**Design.** `export` fills the keys that describe the dataset. `source`: `name` from `config::source()`; `npub` from the identity key file, the key that #2305 signs with (`null` with no file), never from `.env`; `vantage` (from the newest `rounds` row, `null` when it is empty or turned off) and `networks`. `coverage {sessions {ok, other}, months}`, computed from the `sessions` rows that the folder holds. `licence` (from `[identity] licence`, `null` when unset). `cite`: the one line of `data.md#export`. `tables.<table>.columns`: the name, the Parquet type and the meaning (the column comment) of each column. `README.md` is rendered from the manifest by one template, with three queries that run and the limits of the folder. The command (lane app) passes the name, the key file and the licence. The golden folder gains `README.md`. Ordinary cases: no name and no licence; no key file; a folder of `--after`. Out of scope: `--public`; `stats/` and `views.sql` over folders.

**Acceptance**
- [ ] `export::manifest_is_a_dataset` (real engines): on a fixture record, `coverage` equals the test's own SQL over `sessions`, `columns` of each table equals the Parquet schema that DuckDB reads from its files, `source` holds the name, the `npub`, the vantage and the networks of the test installation, and `cite` holds the source, the filter and "as of insert day" with `cut.as_of`
- [ ] `export::readme_from_manifest`: `README.md` names the source, the cut, the filter and the licence of the manifest, its three queries run in DuckDB after `views.sql`, and it holds no path of the machine
- [ ] `export::no_name_no_licence`: with no `[identity]` table `source.name` and `licence` are `null`, the README says "no licence stated", and `cite` starts with the `npub`
- [ ] `export::byte_identical` holds with the new keys and the README: two exports of one cut at one test clock give equal `SHA256SUMS` and equal manifests
