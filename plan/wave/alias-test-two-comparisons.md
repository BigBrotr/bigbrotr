Title: The alias test says alias from one comparison and separate only from two, on a catch-all endpoint or a ws twin, and re-tests every 30 days
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census
Depends on: #749, #730, #703, #732

Replaces: #750

**Goal.** Validation step 4 and the re-tests decide, with one `alias_tests` row per test, when an address is an alias of a relay, through a new mapping version, never over a user's decision.

**Context.** `docs/spec/census.md`: `#alias-test`, `#alias-measured`, `#scheme-pair`, `#alias-row`, `#alias-retest`, `#validation`, `#relay-identity`. The test of study #948 (`DECISIONS.md`): a second comparison, no NIP-77 step. Parts: `store::canon` (#703), NIP-11 (#732), replay (#730). Critical mechanism `alias` (`docs/spec/code.md#critical`).

**Design.** `census::alias`: a pure decision over measured answers. Step 1 on `/bb-<16 random hex>` caches routes by path and catch-all 30 days in `endpoint.catch_all`. Step 3 sends both `REQ`s with `until = now − 300` at once, compares access answers first, and repeats a comparison that is not alias and had something to compare. Each verdict writes `alias_tests`, the `relay` row, `relay_state_log`, and one mapping version on a change; none when its reference is no longer `active`. `dormant` and `operator` rows are never tested. Out of scope: `docs/spec/census.md#open`.

**Acceptance**
- [ ] `alias::volatile_nip11`: replay mode `CatchAll`, the document only at `/`, a new `created_at_lower_limit` per request: step 3 says alias
- [ ] `alias::verdicts`, random path: 404 and 403 route by path (`active`; row `random-path`, `catch_all = 0`, `separate`; the endpoint's next candidate gets this row with no connection); 429, 502, a silent upgrade and a failed connection cache nothing (`active`; `catch_all` NULL, `inconclusive`). Step 3: an `AUTH` challenge on one side in both comparisons is separate; under 10 events is inconclusive, `active`, `recheck_at` within 30 days; a `refused` side gives no verdict
- [ ] `alias::second_comparison` (recorded answers): overlap 0.4 then 1.0 is alias after 4 `REQ`s; 0.4 twice is separate; 0.7 twice, 0.4 then 0.7, 0.7 then 0.4 are inconclusive; 1.0 sends 2 `REQ`s
- [ ] `alias::retest`: an endpoint still catch-all moves `alias_at` of its path aliases with no own test; no result at step 1 writes only its row and waits 1 day; an endpoint with no reference gets none; a separate verdict validates an alias again with its id; an alias verdict for an `active` relay stops collect's connections and writes one mapping version; an `operator` row is never tested
- [ ] `alias::pair_rules`, `alias::pair_same_server` (`TwoPorts`): each case of `docs/spec/census.md#exit-tests`
- [ ] Parts of `docs/EXIT.md#v0.5` row 5 (`tests/acceptance/v0.5-census.sh`: an `alias_tests` verdict for every URL tested; a changed decision changes the relay statistics after the rebuild, no `sightings` row) and row 7 (the Security exit tests, `tools/gate full`)
