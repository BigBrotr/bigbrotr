Title: The seed list of v1.0: a refresh from 48 hours of the soak before the v0.10 close, with the counts of its window kept
Type: Task
Milestone: v0.10
Lane: deploy
Locks: staging
Depends on: #651, owner-proof-seeds

Replaces: #926

**Goal.** Before the v0.10 close, `config/seeds.txt` and `config/cdn-ranges.txt` are written again by `gates/seeds/` from a window of 48 hours of staging record, and `v1.0-seeds.sh window` keeps the counts of that window and passes on them, so the long runs of v1.0 measure the list that v1.0 ships (`docs/EXIT.md#v1.0` row 10).

**Context.** `docs/EXIT.md#v1.0` row 10 (the 48-hour window, the owner, 2026-12-20, in place of 30 days; the criteria over that window and over the 7 days of row 2; both files dated at most 60 days before the tag, start value; each range names its source). `docs/EXIT.md#early-proofs`: `config/` is in the build set (`crates/bigbrotr/build.rs`, `crates/net/build.rs`), so a refresh runs again every proof of the binary; this one comes before the v0.10 close, so the runs of v1.0 come after it, and its date leaves the v1.0 tag inside 60 days. The 7 days: the next run of #run-7d (`v1.0-seeds.sh days`). `docs/spec/census.md#seeds` (source, criteria, order, header, refresh). The tool and the first list: #651. The window counts, a report that each check judges again: #owner-proof-seeds. The first plan (#926) waited 30 days of soak after the 7-day run.

**Design.** Lock `staging`: no install drops the window before its check. The window is the last 48 hours of the soak on every relay of the registry; a run of fewer relays in it (rows 1 and 17) moves the window after that run. On this VM: `gates/seeds/` reads the staging registry, sessions, census rounds and `write_relay_span` of the window and writes both files; one PR in the lane `deploy` changes only `config/seeds.txt` and `config/cdn-ranges.txt`, and its body lists the lines that left and joined. Once it merges, before any install: `COMMIT=<its commit> sh tests/acceptance/v1.0-seeds.sh window`. Out of scope: the tool itself; the first list (#651).

**Acceptance**
- [ ] The refresh PR is merged on `dev`; the header of `config/seeds.txt` names the staging instance, its version, the criteria, a window of 48 hours, the network rate, the relays per event and the bytes per kind
- [ ] `COMMIT=<its commit> sh tests/acceptance/v1.0-seeds.sh window` exits 0 and writes `/work/staging/seeds/window.tsv`
- [ ] A comment gives the commit, the number of lines, the coverage of lines 20 and 100, the window dates and the lines that left and joined
