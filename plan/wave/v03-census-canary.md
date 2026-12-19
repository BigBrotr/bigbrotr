Title: A failed canary or a mass failure stores the round as unknown, so a local outage changes no relay
Type: Feature
Milestone: v0.3
Lane: census
Depends on: v03-census-judge, #632, v03-store-census-reads

Replaces: #642

**Goal.** A round counts only when the canary probe at its end passed and the mass-failure guard held; otherwise it is `unknown`, its census failures are `unknown` `monitor`, collect's rows of its time are not evidence, and no relay changes.

**Context.** The work of #642, with its store reads named. `docs/spec/census.md#canary` (the pool, the probe at each round boundary, the guard at more than 50%, per family `tcp_v6 = monitor` and `rounds.families`), `docs/spec/census.md#refused` (`ENETUNREACH`), `docs/spec/config.md#census` (`canary`), `docs/spec/flow.md#metrics` (`bb_census_canary_ok`). #v03-census-judge already skips a round stored `unknown`.

**Design.** `canary::Pool` (pick and rotate) and `canary::guard(round) -> bool` are pure. The pool reads `Store::canary_counts` once a day and keeps the relays whose counts the answer rule of `core::relay_state` calls answered; the guard reads the round's collect rows from `Store::census_rows`. The probe runs at each slice boundary through the dial of the checks. The census holds its rows of a round until the probe at its end, then writes them with the verdict: on a fail, census `fail` rows become `unknown` `monitor`, `ok` rows stay `ok`, and the `rounds` row gets `canary = fail`, `status = unknown`. Collect rows stay as written. Out of scope: publication (v0.5), `vantage` and `vantage_asn` (v0.5).

**Acceptance**
- [ ] `cycle::outage_drill`: census and collect both run; all egress of the host is dropped for 40 simulated minutes: those rounds are `unknown`, collect's rows of that time are not evidence, no relay changes state or health (`docs/EXIT.md#v0.3` row 9: Census on replay relays; outage drill)
- [ ] `canary::pool_from_fresh_answers`: after 7 simulated days the pool is the 9 relays on 9 hosts with the most answered census checks, never one answered only by collect's socket; before, the first 9 seed lines; `[census] canary` overrides both
- [ ] `canary::mass_failure_guard`: the canary passes but 60% of the `up` relays with a round fail it (census or collect rows): `unknown`; the same share `limited`: `ok`
- [ ] `canary::ipv6_route_lost`: the IPv6 canary fails and the IPv4 one passes: `rounds.families` is `v4`, IPv6 failures are `unknown` `monitor` with `tcp_v6 = monitor`, a relay reachable only over IPv6 keeps its health
- [ ] `bb_census_canary_ok` is 0 during the drill and 1 after it; the log line of an unknown round holds no relay URL
