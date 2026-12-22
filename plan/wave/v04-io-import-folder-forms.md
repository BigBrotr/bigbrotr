Title: import reads a JSONL folder with its sightings, and a public folder without making a relay of a replaced URL or a row of a marked event
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #2005, v04-io-export-public

**Goal.** The two folder forms that an export can write, beside the complete Parquet folder, come back in without loss and without a false row.

**Context.** `docs/spec/data.md#import` ("A folder is read as a folder"), `docs/spec/data.md#export` (the JSONL tree; "`export --public`"), `docs/spec/data.md#events` ("How a stored row becomes richer"). `import` of #2005 reads a Parquet folder or one file of signed events: the sightings of a JSONL folder would be lost. A public folder holds relay URLs of the form `wss://host/…`: by the rule "Addresses" such a URL would become a relay that collect asks. A marked event of a public folder is at `meta`: once imported, a relay that sends the event later writes only a sighting (`crates/store/src/writer.rs`), so the body stays out until a `refetch` (v0.5).

**Design.** A path that holds `MANIFEST.json` is an export folder in either format. For a JSONL folder the import reads `events/` and `sightings/`: a sightings line gives what a Parquet row gives. For a folder with `"access_mode": "public"`: a URL whose path is `/…` enters no registry and its sightings are not written; the report (`bigbrotr.import/1`) counts them, and an event with no other sighting gets that of the pseudo relay. An event row with a true mark (`deletion_requested`, `vanish_requested`, `expired`) is skipped with its sightings and counted in `events.marked` of the report (`docs/spec/cli.md#import` gains the key: a `Spec change:` line). Ordinary cases: a JSONL folder with no sightings file; a marked event that the installation already holds (nothing changes). Out of scope: the export side (#v04-io-export-public).

**Acceptance**
- [ ] `import::jsonl_folder_keeps_sightings` (real engines): the import of a JSONL folder writes each sighting on its URL with its method and access, an alias URL among them, as the import of the Parquet folder of the same cut does
- [ ] `import::public_folder` (real engines): a public folder imports with exit 0; no row of `events` and `sightings` has the id of a marked event, the report counts them in `events.marked`, and the event that a relay sends later is stored at `full`
- [ ] `import::replaced_url_enters_no_registry`: after the import of a public folder with two secret paths of one host, `relays` has no row whose URL holds `/…`, the report counts the sightings of the replaced URL, and an event that had only those has the sighting of the pseudo relay
