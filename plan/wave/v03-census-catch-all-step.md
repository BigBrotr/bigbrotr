Title: The census runs step 1 of the alias test on each endpoint and parent path with two or more active relays, and keeps catch_all for 30 days
Type: Feature
Milestone: v0.3
Lane: census
Depends on: v03-store-collect-census-reads

**Goal.** From v0.3 the `endpoint` table says, for each endpoint and parent path that holds two or more `active` relays, whether the host is catch-all there, so that history walks once per endpoint (#v03-collect-history-once-per-endpoint) before `"discovered"` reaches the catch-all hosts.

**Context.** `docs/spec/census.md#alias-test` (step 1, its answers and their reading; the Release line: v0.3 runs it without its NIP-11 GET) and `#alias-retest` (the endpoint test: every 30 days; no result waits 1 day); `docs/spec/collect.md#one-walk` and the `DECISIONS.md` row "History walks once per catch-all endpoint" (the history simulation of 2026-12-21: 11,671 of 12,492 corpus URLs on hosts with two or more URLs; `nos.lol` 28 paths). The row: `docs/spec/data.md#postgresql`, table `endpoint`; the census reads each relay's key and row with `Store::relay_endpoints` and writes a result with `Store::endpoint_result` (#v03-store-collect-census-reads). Replay mode `CatchAll` (`crates/replay/src/hostile.rs`). This is a split of step 1 out of the v0.5 alias test (#1098, #1139), which then uses it.

**Design.** `census::catch_all`: a pure reading of the answers of step 1 (routes by path, catch-all, no result) and a round that, for each endpoint and parent path with two or more `active` relays and a `catch_all` NULL, or a `catch_all_at` older than 30 days, opens `<parent>/bb-<16 random hex>`, sends `["REQ", <sub>, {"limit":1}]`, and writes `catch_all`, `catch_all_at`, `random_access` and `random_event` (`random_doc_norm` stays NULL until v0.5). No result writes nothing and tries again after 1 day. Each connection counts in the host's budget and sets the host pause as everywhere. Hostile, race and restricted cases: HTTP 429 or `CLOSED rate-limited:` (no result, host pause), an upgrade with no valid NIP-01 answer (no result), a relay set `dormant` during the round (the endpoint drops below two: no test). Out of scope: steps 2 and 3, `alias_tests` rows, verdicts (v0.5).

**Acceptance**
- [ ] `catch_all::step1_reading`: replay `CatchAll` gives `catch_all = true`; 404 and 403 give `false`; 429, 502, a silent upgrade and a failed connection give no row and a retry after 1 day
- [ ] `catch_all::round_scope` (real engines): an endpoint with one `active` relay gets no test; one with two gets one test per parent path; a row 31 days old is tested again, one 29 days old is not
- [ ] `catch_all::in_budget`: the test connections count in `relay_status.conns_hour` of the host, and a paused host gets none
