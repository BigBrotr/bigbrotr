Title: Run: a refresh of the seed list over 48 hours of staging record lands before the tag and passes EXIT v1.0 row 10
Type: Task
Milestone: v1.0
Lane: deploy
Depends on: #651, run-7d, owner-proof-paths

Replaces: #926

**Goal.** `config/seeds.txt` and `config/cdn-ranges.txt` of the v1.0 tag come from the newest refresh of `gates/seeds/` with a window of 48 hours of staging record, each seed met the criteria over that window and over the 7 days of the 7-day run, and `v1.0-seeds.sh` passes (`docs/EXIT.md#v1.0` row 10).

**Context.** `docs/EXIT.md#v1.0` row 10 holds the pass values (the 48-hour window, the owner, 2026-12-20, in place of 30 days; the criteria over that window and over the 7 days of row 2; both files dated at most 60 days before the tag, start value; each range names its source). `docs/spec/census.md#seeds`: source (staging only, never a CI runner), criteria, order, header, per-line numbers, refresh ("for v1.0 at the end of a 7-day run"). `docs/spec/deploy.md#staging` and `docs/spec/data.md#kind-groups` (the bytes per kind of the header). The tool and the first list: #651. The 7 days: #run-7d. `docs/EXIT.md#early-proofs`: the list counts at v1.0 while `gates/seeds/` has not changed since the commit that wrote it, and while its date is within 60 days of the tag; else the refresh runs again. `v1.0-seeds.sh` reads the 48-hour window after #owner-proof-paths. The first plan (#926) waited 30 days of soak.

**Design.** At the end of the 7-day run, on this VM: `gates/seeds/` reads the staging registry, sessions, census rounds and `write_relay_span` of the last 48 hours, writes both files, and a PR in the deploy lane changes only `config/seeds.txt` and `config/cdn-ranges.txt`; its body lists the lines that left and joined the list. Out of scope: the tool itself (v0.3), the first list of v0.3.

**Acceptance**
- [ ] The refresh PR is merged on `dev`; the header of `config/seeds.txt` names the staging instance, its version, the criteria, a window of 48 hours, the network rate, the relays per event and the bytes per kind
- [ ] `sh tests/acceptance/v1.0-seeds.sh` exits 0: `docs/EXIT.md#v1.0` row 10 (Seed list validated over days)
- [ ] A comment whose first line is `Proof: v1.0 row 10: ok commit=<the commit that wrote config/seeds.txt>` gives the number of lines, the coverage of lines 20 and 100, the window dates and the 7-day check result
