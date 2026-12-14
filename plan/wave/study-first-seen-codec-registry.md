Title: Study: the codec of first_seen when staging collects every relay of the registry
Type: Task
Milestone: v0.3
Depends on: #1259

**Goal.** One `DECISIONS.md` row keeps or changes the codec of `first_seen` (`DateTime64(3)` with ZSTD(3)) from its bytes per sighting at the full relay set, before the v0.3 close settles the codecs, and gives the millisecond cost per sighting that the disk estimates use.

**Context.** `DECISIONS.md`, row "`first_seen` stays `DateTime64(3)`" (#524): on 19 relays (2.43 sightings per event) ZSTD(3) cost 2.075 B per sighting, Delta+ZSTD(3) 2.237, DoubleDelta+ZSTD(3) 2.249, seconds 0.541. The gap between Delta+ZSTD and ZSTD fell from 14.7% at 1.32 sightings per event to 8.7% at 1.93 and 7.8% at 2.43. At 9.69 relays per event ([data.md#engines](docs/spec/data.md#engines)) it can turn. The cost over seconds stayed at 1.53 B. `docs/spec/data.md#freeze`: codecs are physical, settled at the v0.3 close. `docs/spec/deploy.md#sizing` uses 1.53 B. Staging collects every relay of the registry after #1259. The probe: `gates/first-seen/run` (`--hours`, `--relays`).

**Design.** After at least 24 h of staging on every relay of the registry, run `gates/first-seen/run` on its record (read only), and again with `--relays` at about a quarter and a half of the relays, for the trend in sightings per event. Options:
- A: milliseconds with ZSTD(3), as now.
- B: milliseconds with the best other codec of the three.

Threshold: keep A unless B is more than 10% smaller. When the cost over seconds differs from 1.53 B by more than 0.2 B, the same plan PR corrects the estimates that use it (`docs/spec/deploy.md#sizing`, `docs/spec/data.md#projection`, `docs/ARCHITECTURE.md`). Out of scope: the time unit, which is settled at the v0.2 close.

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: first_seen codec at the full relay set" with the `DECISIONS.md` row
- [ ] `gates/first-seen/run` on the record of every relay of the registry prints `rows N` (N at least 10,000,000) and `bytes_per_row` for each of the four tables
