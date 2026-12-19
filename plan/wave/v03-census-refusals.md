Title: One refusal rule on every surface: paused (rate limit), refuses this installation, one connection a day after 7 days of HTTP 403, dormant after 30 days
Type: Feature
Labels: critical
Milestone: v0.3
Lane: census, collect
Depends on: v03-census-judge, v03-store-census-writes

Replaces: #643

**Goal.** A run of refused rounds is never `down`: it reads "paused (rate limit)", then "refuses this installation" from 7 days, gets one connection a day after 7 days of HTTP 403 only, and is `dormant` with reason `refused-30d` from 30 days.

**Context.** #643 with its store doors named. `docs/spec/census.md`: `#refusals`, `#life-cycle` (`refused-30d`), `#registry-writes`, `#cadence`, `#reading` (one constant per `refused` line). `docs/spec/collect.md#backoff` (rules 6 and 7), `docs/spec/api.md#res-relay` (`refused.words`). The pause itself is #589. Gate tests of `docs/EXIT.md#v0.3` row 9.

**Design.** `refusal::words(run, now) -> Words` is pure in `crates/census/src/refusal.rs`, from `refused_since`, whether every refused round of the run was HTTP 403, and `cf_mitigated`; at a start the run comes from `refused_since` and the rows since it. At each judged round the census writes a changed `refused_since` with `CensusLock::refused_since`; when a run reaches 7 days of 403 only, `CensusLock::pause_403` sets the host pause and renews it at each 403, and the first round that is not refused ends it with `CensusLock::end_403`. In `crates/bigbrotr/src/collect/` (lane collect): while the host pause is longer than 6 h the scheduler drops the actors of that host's relays that hold no open socket, and takes them up again from `probe` when the pause ends. The line constants serve `census status` and `relay show` (#v03-app-relay-cmds). Out of scope: rate-limit parsing (v0.2), the relay document (#630).

**Acceptance**
- [ ] `cycle::refused_never_judges`: HTTP 429, 403, 503 with `Retry-After`, `CLOSED rate-limited:` and a rate `NOTICE`: health unchanged after 100 rounds; both roles obey the pause; "paused (rate limit)" before 7 simulated days, "refuses this installation" after; `dormant` with `refused-30d` after 30, re-checked daily, `active` at its first answer; 503 without `Retry-After` and no socket to the host: `down`, then `dormant`
- [ ] `cycle::blocked_403_daily`: HTTP 403 on every upgrade: after 7 simulated days one connection a day, none from collect, the line "refuses this installation since <date> (HTTP 403)"; with `cf-mitigated: challenge` "blocked by the CDN's bot protection"; the first 101 brings collect back; a relay of the same host keeps its delivering live socket
- [ ] `retry::blocked_403_drops_actor`: the host pause is 86,400 s and collect drops the actor; an answer that is not a 403 gives it back
- [ ] `refusal::run_rules`: an unknown round keeps `refused_since`; an answered, `limited` or failed round clears it; a census restart keeps the run and its words; every line equals `docs/spec/census.md#reading` byte for byte
