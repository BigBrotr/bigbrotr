Title: store::lookup fills the v0.3 relay, relay list, sessions and checks documents, and the list counts carry their addresses
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store
Depends on: #627, #552, #629, #557, v03-store-address-counts, v03-census-checks-address-read

Replaces: #630

**Goal.** `lookup::relay`, `lookup::relays`, `lookup::sessions` and `lookup::checks` fill `RelayDoc`, `RelaysDoc`, `SessionsDoc` and `ChecksDoc` with the v0.3 fields, and every relay count of the list carries its distinct addresses.

**Context.** The documents of #630; the address read: #v03-store-address-counts. `docs/spec/api.md#res-relays` (filters, `matching` exact, `counts`), `docs/spec/api.md#res-relay` (v0.3: `refused`, `pace`, `live`, `copies`, `alerts`, `aliases`, `twin`, `latest.open` with phases and family, `latest.read`, `latency`, `open_success`, `state_reason`; the `-/checks` and `-/sessions` pages). Views `bb.relay`, `bb.relay_check_latest`, `bb.session` (#627); `relay_status` with `refused_since` (#557); the refusal words and round judging from `core::relay_state` (#629).

**Design.** `counts.addresses`: `lookup::address_counts` of the collected and of the known relays. `refused`: the fields of `docs/spec/api.md#res-relay`, from `refused_since`. `open_success`: `core::relay_state` over 7 days of rounds and `checks`, as counts. `latency`: medians of the `ok` census `open` and `read` checks of 24 h, with `vantage.families` of the latest round. `collected` by the rule of `docs/spec/api.md#res-relays`; `last_check_ms` is the latest check that ran, never a `skip`. `live` from `relay_status.socket` and open sessions; `copies` from closed `live` and `req` sessions, the `found` of `neg` sessions apart in `copies.announced`; `twin` by `docs/spec/api.md#res-relay`; `alerts`: `SoleSourceHigh` and `ListedRelayDown` facts. `pace`: the pace rule of `docs/spec/census.md#pace` step 2. `collection`, `events_30d`, `seen_only_here`, software and NIP-11 fields stay `null` (v0.4, v0.5). Out of scope: `census status` (#563), the text (#626), the commands (#1756).

**Acceptance**
- [ ] `lookup::relay_twin_and_counts` as `reader`: `twin` of `wss://h` is `ws://h` when that is `active`, `null` when it is an alias of `wss://h` (then in `aliases`); `counts.addresses` equals `lookup::address_counts` of the collected and of the known relays of the fixture
- [ ] `lookup::refusal_words`: runs of refused rounds of 6 days, 8 days and 8 days of 403 with `cf-mitigated` give `paused`, `refuses` and `bot_protection`; a `dormant` relay gives `state_reason` `refused-30d`
- [ ] `lookup::open_success_counts`: a round whose fresh `open` failed while a collect `live` row overlapped it counts `limited`; an `unknown` round counts `unknown`; the counts add up to `attempted`
- [ ] `lookup::relay_list_filters`: each filter and sort on a 50-relay fixture gives the rows of a direct SQL query, and `matching` equals their count; with collect off no relay has `collected` true; a relay in a refusal pause keeps the `last_check_ms` of its last check before the pause
- [ ] `lookup::checks_page`: `open` rows of both writers carry `phases_ms` (a phase not reached is `null`, never 0), `family`, `ip` and `cdn`; `read` rows carry `events`; `type`, `since` and `until` filter, and the cursor gives every row once
