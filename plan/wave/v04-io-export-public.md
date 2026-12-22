Title: export --public writes a folder that may leave the machine: no secret relay path, and no content of an event that is marked when the export runs
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #712, v04-io-manifest-dataset, v04-io-folder-views-stats

**Goal.** An operator gives an export folder to a stranger without the path of a secret relay and without the content of an event that its author asked to delete.

**Context.** `docs/spec/data.md#export` ("`export --public`"), `docs/spec/api.md#export` ("Public"), `docs/spec/api.md#res-event` (the read-time rule of a marked event in `public` mode). The complete folder of #712 holds the URL of each relay with `secret_path` (`docs/spec/census.md#url-rules`, R11) and the content of marked events, with the marks of its cut. The flag leaves out no kind: the encrypted and the restricted kinds are written as stored.

**Design.** `jobs::io::export` takes `public`. With it:
- the URL of a relay with `secret_path` has its path as `/…` in every file, the statistics files, `MANIFEST.json` (`filter.relay`, `cite`) and `README.md` among them;
- an event with `deletion_requested`, `vanish_requested` or `expired` is written at `level` `meta` (no content, `tags` `[]`, `sig` as at `meta`) with its mark true, so a JSONL folder leaves it out;
- a mark is true when the export runs, not at the cut, in the content rule and in the three mark columns: one read of the marks at the start of the run, for every file.

The manifest has `"access_mode": "public"` and `left_out {secret_paths, marked_events}`; without the flag both are 0 and the plan prints the line of `data.md#export`. Ordinary cases: no secret path; no marked event. Out of scope: the import of such a folder (#v04-io-import-folder-forms); the mark `protected` (#2308); serving a folder over HTTP.

**Acceptance**
- [ ] `export::public_leaves_out` (real engines): a public export of a fixture with a secret path (also as `--relay`) and a deleted event holds neither the path nor the content of the event as text in any file, the event is at `meta` with `deletion_requested` true, `left_out` counts each, and a kind 4 and a kind 30078 event are in the files as in the complete export
- [ ] `export::public_marks_at_the_run`: a deletion request that enters after the cut and before the export takes the content of its event out of the public folder and sets its mark; the complete folder of the same cut holds the content; two public exports with no new mark between them are byte-identical
- [ ] `export::private_plan_names_public`: the plan of an export without the flag prints the number of relay URLs with a secret path and of marked events, and the flag; its manifest has zeros in `left_out`
