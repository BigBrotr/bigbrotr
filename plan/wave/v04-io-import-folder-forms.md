Title: import reads a JSONL folder with its sightings, and a public folder without making a relay of a replaced URL
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #2005, v04-io-export-public

**Goal.** The two folder forms that an export can write, beside the complete Parquet folder, come back in without loss and without a false row.

**Context.** `docs/spec/data.md#import` ("A folder is read as a folder"), `docs/spec/data.md#export` (the JSONL tree and the seven keys of a sightings line; "`export --public`"). `import` of #2005 reads a Parquet export folder or one file of signed events: the sightings of a JSONL folder would be lost. A public folder holds relay URLs of the form `wss://host/…`: by the rule "Addresses" an unknown URL enters the registry, so the replaced URL would become a relay that collect asks, and two secret relays of one host would become one.

**Design.** A path that holds `MANIFEST.json` is an export folder in either format. For a JSONL folder the import reads `events/` and `sightings/`: each sightings line gives `url`, `relay`, `method`, `access`, `import_id` and `first_seen_ms`, as a Parquet row does. For a folder with `"access_mode": "public"`: a URL whose path is `/…` enters no registry and its sightings are not written; the report (`bigbrotr.import/1`) counts them, and an event with no other sighting gets that of the pseudo relay. Its events are imported as those of any folder, at their levels. Ordinary cases: a JSONL folder with no sightings file; a public folder with no replaced URL. Out of scope: the export side (#v04-io-export-public).

**Acceptance**
- [ ] `import::jsonl_folder_keeps_sightings` (real engines): the import of a JSONL folder writes each sighting on its URL with its method and access, an alias URL among them, as the import of the Parquet folder of the same cut does
- [ ] `import::public_folder` (real engines): a public folder imports with exit 0, and its events equal those of the import of the complete folder of the same cut, a marked event with its content among them
- [ ] `import::replaced_url_enters_no_registry`: after the import of a public folder with two secret paths of one host, `relays` has no row whose URL holds `/…`, the report counts the sightings of the replaced URL, and an event that had only those has the sighting of the pseudo relay
