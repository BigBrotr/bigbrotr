Title: The export manifest describes a dataset: its source and vantage, coverage, licence, cite, the columns, and a README
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io, app
Depends on: #691, #712, v04-app-identity-source, v04-io-manifest-source-signature

**Goal.** A stranger who opens an export folder knows what it is, who made it and from where, what it covers, how to open it and how to cite it, from the files of the folder alone.

**Context.** `docs/spec/data.md#export` (the example of `MANIFEST.json`; "From where the source observed, and how much", "The manifest describes a dataset", "`README.md`"), `docs/spec/api.md#export` ("For a stranger"), `#cut` ("The cut names its source"). #691 fixes the schema and the golden folder with every key, and #712 writes the keys of the cut, the filter, the tables and the files. `config::source()`: #v04-app-identity-source. The name, the `npub` and the signature: #v04-io-manifest-source-signature, which signs the bytes of the manifest whatever keys it holds.

**Design.** `export` fills the keys that describe the dataset. `source` gains `vantage` (from the newest `rounds` row, `null` when it is empty or turned off) and `networks`. `coverage {sessions {ok, other}, months}`, computed from the `sessions` rows that the folder holds. `licence` (from `[identity] licence`, `null` when unset). `cite`: the one line of `data.md#export`. `tables.<table>.columns`: the name, the Parquet type and the meaning of each column, the text of its column comment. `README.md` is rendered from the manifest by one template, with three queries that run and the limits of the folder. The command (lane app) passes the source and the licence. The golden folder gains `README.md`. Ordinary cases: no name and no licence; no key file; a folder of `--after`. Out of scope: `--public` (#v04-io-export-public); `stats/` and `views.sql` over folders (#v04-io-folder-views-stats).

**Acceptance**
- [ ] `export::manifest_is_a_dataset` (real engines): on a fixture record, `coverage` equals the test's own SQL over `sessions`, `columns` of each table equals the Parquet schema that DuckDB reads from its files, `source` holds the name, the `npub`, the vantage and the networks of the test installation, and `cite` holds the source, the filter and "as of insert day" with `cut.as_of`
- [ ] `export::readme_from_manifest`: `README.md` names the source, the cut, the filter and the licence of the manifest, its three queries run in DuckDB after `views.sql`, and it holds no path of the machine
- [ ] `export::no_name_no_licence`: with no `[identity]` table `source.name` and `licence` are `null`, the README says "no licence stated", and `cite` starts with the `npub`
- [ ] `export::byte_identical` holds with the new keys and the README: two exports of one cut at one test clock give equal `SHA256SUMS` and equal manifests
