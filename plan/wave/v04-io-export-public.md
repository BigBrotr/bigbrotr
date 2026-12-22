Title: export --public writes a folder that may leave the machine: no secret relay path in any file
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #712, v04-io-manifest-dataset, v04-io-folder-views-stats

**Goal.** An operator gives an export folder to a stranger without the path of a secret relay.

**Context.** `docs/spec/data.md#export` ("`export --public`"), `docs/spec/api.md#export` ("Public"). The complete folder of #712 holds the URL of each relay with `secret_path` (`docs/spec/census.md#url-rules`, R11) in the `relays` file, the sightings, the sessions, the statistics files, and, with `--relay`, in the manifest and the README. In `public` mode a reader with no token gets the record as it is stored, with its marks, and needs a token for the secret paths: the flag changes nothing else.

**Design.** `jobs::io::export` takes `public`. With it the URL of a relay with `secret_path` has its path as `/…` in every file that names it: one mapping, made once from the registry and applied to each file that has a relay URL column, to the statistics files, to `filter.relay` and `cite` of `MANIFEST.json` and to `README.md`. Two secret paths of one host read as one relay. The manifest has `"access_mode": "public"` and `left_out {secret_paths}`; without the flag the count is 0 and the plan prints the line of `data.md#export`. Every event is written as in the complete folder: its level, its content, its marks. Ordinary cases: no secret path; a secret relay that is an alias; a secret path as `--relay`. Out of scope: the import of such a folder (#v04-io-import-folder-forms); serving a folder over HTTP.

**Acceptance**
- [ ] `export::public_leaves_out` (real engines): a public export of a fixture with two secret paths of one host, one also given as `--relay`, holds neither path as text in any file of the folder, the two read as one relay `wss://<host>/…`, and `left_out.secret_paths` is 2
- [ ] `export::public_keeps_the_record`: every row that names no secret relay equals the complete export of the same cut, a deleted event with its content and its mark and a kind 4 event at its stored level among them; two public exports of one cut are byte-identical
- [ ] `export::private_plan_names_public`: the plan of an export without the flag prints the number of relay URLs with a secret path, and the flag; its manifest has `left_out.secret_paths` 0
