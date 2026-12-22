Title: export --public writes a folder that may leave the machine: no secret path, no content of a marked event, no row of a withheld kind
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #712, v04-io-manifest-dataset, v04-io-folder-views-stats

**Goal.** An operator gives an export folder to a stranger and gives no more than `public` mode gives an anonymous reader.

**Context.** `docs/spec/data.md#export` ("`export --public`"), `docs/spec/api.md#export` ("Public"), `docs/spec/README.md#vocabulary` ("withheld kinds"). The complete folder of #712 holds the URL of each relay with `secret_path` (`docs/spec/census.md#url-rules`, R11), the content of events that their author asked to delete, and the events of the withheld kinds, which `samples`, `transitions` and `sessions.unserved` name too.

**Design.** `jobs::io::export` takes `public`. With it:
- the URL of a relay with `secret_path` has its path as `/…` in every file, `MANIFEST.json` (`filter.relay`, `cite`) and `README.md` among them;
- an event with `deletion_requested`, `vanish_requested` or `expired` is written at `level` `meta` (no content, `tags` `[]`, `sig` as at `meta`), so a JSONL folder leaves it out;
- no row of `events`, `sightings`, `samples` or `transitions` names an event of a withheld kind, and `sessions.unserved` is `[]`;
- `stats/` holds, of a withheld kind, only the rows over all relays of a day or a month that has ended at the cut (`kind_day`, `replication`): `relay_kind_month` has no such row, `relay_day` is not written, and with fewer than three collected relays no such row is written.

The manifest has `"access_mode": "public"` and `left_out {secret_paths, marked_events, withheld_kinds, withheld_events}`; without the flag every count is 0 and the plan prints the line of `data.md#export`. Ordinary cases: no secret path; a filter whose kinds are all withheld. Out of scope: the import of such a folder (#v04-io-import-folder-forms); the mark `protected` (#v06-serve-protected-public); serving a folder over HTTP.

**Acceptance**
- [ ] `export::public_leaves_out` (real engines): a public export of a fixture with a secret path (also as `--relay`), a deleted event, and events of kinds 4, 30078 and 1234 (one with a spot check) holds none of the five as text in any file, `left_out` counts each, and two such exports of one cut are byte-identical
- [ ] `export::public_statistics`: `kind_day` equals that of the complete folder; `replication` but for a withheld kind in the month of the cut; `relay_kind_month` but for the replaced URLs and the withheld kinds; there is no `relay_day`; with two collected relays no file has a row of a withheld kind
- [ ] `export::private_plan_names_public`: the plan of an export without the flag prints the number of relay URLs with a secret path and of withheld kinds in the filter, and the flag; its manifest has zeros in `left_out`
