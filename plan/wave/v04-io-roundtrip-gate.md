Title: A gate test runs the round trip of EXIT v0.4 rows 3 and 4 on two installations at small size
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data-io
Depends on: #712, #708, v04-io-import-run, v04-store-seed-days, v04-data-day-steps, #689, #694, #695, #697, #698, v04-schema-collect-never-ran

Replaces: #714

**Goal.** A test runs the export of installation A and its import into installation B on real engines and checks the pass values of `docs/EXIT.md#v0.4` rows 3 and 4, so that the held-out scripts pass on their first run.

**Context.** `docs/EXIT.md#v0.4` row 3, as it reads today: A holds events made and signed with keys made for the run (`nsec1` in the content of some, in a tag of others, the kind 0 profile of each such key, kind 3 lists of other made keys that tag them) and at least 3 aliases set with `store::canon::alias`; B has no record rows and some addresses of A, one in another state that is no alias decision; A01 to A08 are equal on A and B after the insert days of both are closed; A06 and A07 return every made key with `nsec1`; each address of A's relays file is one relay of B; the import report lists the known address in `conflicts`. Row 4: the manifest read by DuckDB; the same `events` and `sightings` rows and counts of `bb.event` and `bb.sighting`; `sig` equal; two exports with equal checksums. A01 to A08: `docs/spec/api.md#reference-analyses` (#708). The owner's scripts `v0.4-roundtrip.sh` and `v0.4-export.sh` run real collect and `bigbrotr-replay serve --events` in their start window at the close.

**Design.** `crates/jobs/tests/io/roundtrip.rs`: two installations, each a pair of test databases. The rows of A are written by `seed_days` on the two insert days before yesterday (`docs/spec/code.md#closed-days`, #v04-store-seed-days), and the import into B, where collect never ran (#v04-schema-collect-never-ran), runs with a test clock on yesterday, so `jobs::stats::day::run` closes every day at once. Out of scope: the import at size, converters of other data.

**Acceptance**
- [ ] `io::roundtrip_reference_analyses`: A01 to A08 give the same rows on A and B, and A06 and A07 return every made key with `nsec1`
- [ ] `io::roundtrip_relay_ids`: every address of A's relays file is one relay of B with its own id; the states follow `docs/spec/data.md#import`, and `conflicts` lists the one conflict
- [ ] `io::roundtrip_rows` (differential): the same `events` and `sightings` rows (`src` the only difference), `sig` equal on every event row, and equal counts of `bb.event` and `bb.sighting`
- [ ] `io::export_twice`: two exports of one cut have equal file lists and checksums, and DuckDB reads the counts of the manifest
- [ ] Part of `docs/EXIT.md#v0.4` rows 3 and 4: Round trip between two installations, Export round trip
