Title: The write probe asks a relay that refuses it with a fixed answer once a week, not four times a day
Type: Feature
Milestone: v0.5
Lane: census
Depends on: #738

**Goal.** A relay that answers the probe with `blocked:`, `restricted:`, `payment-required:` or `pow:` each time gets one probe a week from an installation, not 4 writes a day for ever.

**Context.** `docs/spec/census.md#write-probe` ("Limits": the rule of 3 equal fixed refusals; the kind 0 of the probe key). The study of #953 found that 164 of 300 relays answer `blocked:` or `restricted:` to kind 30078 from a new key, so most relays got 4 refused writes a day from each installation that probes. #738 builds the probe; this issue adds the rule. Found by the review of the network side (2026-12-22, P1).

**Design.** `census::probe` keeps, per relay, the prefix of its last `write` answers in a row from the `write` rows of `checks` (no new column): after 3 `fail` rows in a row with one prefix of the fixed set (`blocked`, `restricted`, `payment-required`, `pow`, and `auth-required` when the write after AUTH failed too), the next write of that relay is due 7 days after the last one (start value); an `ok`, or a `fail` with another reason, ends the run and the slots return. `retained` and `stored` read nothing while there is no accepted write. A write older than 28,800 s gives no `c write` tag (rule G4 of `docs/spec/nip66.md#rules`), so between two weekly probes the 30166 has none. Hostile, race and restricted cases: a relay that alternates `blocked:` and `restricted:` has no run of 3 and keeps the daily slots; a census restart reads the run from `checks`; `rate-limited` keeps its own rule of 24 h. Out of scope: PoW probes (a later row).

**Acceptance**
- [ ] `probe::fixed_refusal_weekly` (fake clock, replay): a relay that answers `blocked:` to every write gets 3 writes, then one each 7 simulated days; a relay that answers `OK true` once after that gets its slots back
- [ ] `probe::fixed_refusal_run_from_checks`: after a census restart in the weekly state the next write is still 7 days after the last one
- [ ] `probe::other_answers_keep_slots`: `rate-limited:` gives the 24 h rule, `invalid:` and alternating prefixes keep 4 writes a day
