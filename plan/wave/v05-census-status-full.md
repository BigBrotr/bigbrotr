Title: census status gives the counts per network, the last 24 hours of discovery and of the life cycle, the write probe and publication
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, store
Depends on: #726, #727

**Goal.** `bigbrotr.census.status/1` holds the v0.5 facts of `census status`: one item per network, the last 24 h, the write probe and publication, each count from the stored rows.

**Context.** `docs/spec/census.md#reading` (the example of `census status`, and the paragraph after it: what each v0.5 count counts), `docs/spec/cli.md#census` ("from v0.5 also the counts per network, the last 24 hours of discovery, the write probe and publication"). `crates/census/src/status.rs` says "The lines of v0.5 (networks, the last 24 h, the write probe, publishing) are not here yet", and no issue fills them: #748 prints the document only. Its counts are read by `Store::census_status` (`crates/store/src/census.rs`). Tables: `relay`, `candidate` and `relay_state_log` (v0.3), `checks` and `rounds`, `own_events` and `own_event_send` (#727). The keys `write_probe` and `[census.publish] enabled`: #726.

**Design.** `Store::census_status` reads the new counts in the transaction and the statements of the v0.3 ones, and `census::status` puts them into three fields: `networks` (per network with relays: the `active` relays by health, the `dormant` relays, the median `ms` of the `ok` census `open` rows of 24 h, nearest rank), `last_24h` (`discovered`, `validated`, `aliases_found`, `went_down`, `came_back`, as the spec counts them) and `probe` and `publish` (on or off, with the counts of 24 h when on). Hostile, race and restricted cases: a network with relays and no `ok` `open` row in 24 h has median `null`; a round that commits during the read counts only committed rows; a stopped census still gives every count from the tables, with `running_since_ms` `null`. Out of scope: the v0.3 counts that are 0 today (#2234), the text of the lines (#748), `census discover` (#749).

**Acceptance**
- [ ] `status::networks` (real engines): relays on clearnet and Tor in each health and `dormant`, with `ok` `open` rows of 24 h: one item per network that has relays, each count and median equal to the test's own SQL; a network with no relay has no item
- [ ] `status::last_24h`: relays and candidates discovered 23 h and 25 h ago, and `relay_state_log` rows of `validated`, `alias-test` to `alias`, health `down`, and `up` after `down`, inside and outside the 24 h: each count equals the test's own SQL over the 24 h before the read
- [ ] `status::probe_and_publish`: off, `probe` and `publish` are off with no counts; on, the relays and `write` rows of 24 h by status, the `own_events` signed and the `own_event_send` rows acknowledged and waiting equal the test's own SQL
