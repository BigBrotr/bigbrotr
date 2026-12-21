Title: Run: the full-density month with its export and import round trip, as soon as its code is in dev, passes EXIT v1.0 row 6
Type: Task
Milestone: v1.0
Depends on: #714, #744

Replaces: #920

**Goal.** One month at 10 G sightings was written, compacted, read, exported and imported in two orders, and passed the day pass with a simulated audit day, as soon as the code that row 6 measures is in `dev`, and `v1.0-density.sh` passes (`docs/EXIT.md#v1.0` row 6).

**Context.** `docs/EXIT.md#v1.0` row 6 holds the pass values (start values). `docs/spec/code.md#load-test` rows "Full-density month" and "Parquet round trip"; job `density` of `tools/longrun` (`gates/density/run`, timeout 12 h), whose report `v1.0-density.sh` reads. `docs/spec/deploy.md#exit-tests` (export round trip). The study #523 measured the write side; the Parquet path was decided by #525. The code: export and import between two installations (#714), the audit rows that the day pass reads (#744). `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): the report counts at v1.0 while no file of its paths (build, stack, `gates/density/`) changed since its commit; else the job runs again. The first plan (#920) waited for the v0.5 close.

**Design.** `tools/longrun add density`, on cores 16 to 23; comment `Check after: <now + 12 h, UTC, as 2027-01-05T14:00Z>`, label `needs-time`, end. On the month of the report: `bigbrotr export` and `import export` into empty databases in the two orders of row 6, each compared by `FINAL` counts and an order-free checksum per table; the two scans as `reader`; one day pass per insert day with a simulated audit day; one rebuild of the month's statistics. A failure: `needs-time` removed and one `correctness` issue per defect; the job runs again on a build with the fixes. Out of scope: the fixes; the layout decision (#523).

**Acceptance**
- [ ] `tools/longrun status` shows `density ok` with `rows 10000000000` or more and its `commit=<sha>`
- [ ] `COMMIT=<sha> sh tests/acceptance/v1.0-density.sh` exits 0: `docs/EXIT.md#v1.0` row 6 (Full density)
- [ ] A comment whose first line is `Proof: v1.0 row 6: ok commit=<sha>` gives each value of row 6 with its measured number, the import orders with their checksums, and the day pass and rebuild times
