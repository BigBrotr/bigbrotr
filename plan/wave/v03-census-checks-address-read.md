Title: The census checks each due relay with open and read on a fresh connection inside the budget it shares with collect, and census status counts their addresses
Type: Feature
Milestone: v0.3
Lane: census
Depends on: #563, #631, #633, v03-store-address-counts, #1750

Replaces: #1751, #634

**Goal.** Each `active` relay in scope gets an `open` + `read` check on a fresh connection every 30 min, stored as census rows of `checks`, inside the connection budget shared with collect.

**Context.** #1751, waiting for the address read of #630 only: #v03-store-address-counts. `docs/spec/census.md`: `#checks`, `#check-result`, `#cadence` (a `dormant` relay at once at its `recheck_at`), `#pace`, `#scope`; `docs/spec/collect.md#limits`. Dial and phases: #633; `net::validate`, the `User-Agent`, the CDN ranges: #631.

**Design.** `monitor::Check::{Open, Read}` maps a dial outcome to a row, pure: status, reason, `ms` = `tcp_ms + tls_ms + upgrade_ms`, the phases, `family`, `ip`, `tcp_v4`, `tcp_v6`, `cdn`, `host_sockets`, the kept headers; for `read` `events`, `auth_challenge`, the `CLOSED` prefix, a refused-class `NOTICE` as `rate-limited`; `reason_text` without URLs or addresses, at most 200 characters. Each round takes the relays from `Store::census_relays` and collect's socket state (`host_sockets`, the `down` relays that collect does not read) from `Coordination::relay_statuses`, picks the due ones, reads the host's pause and counts with `Coordination::host`, counts each connection before its dial (`Coordination::count_connection`), writes the pause of a refused answer (`Coordination::pause_host`, as collect does) and holds its rows until the round ends. `census status` counts addresses with `lookup::address_counts`. Out of scope: judging (#1758), canary (#1759), refusal words (#1760), the v0.5 checks.

**Acceptance**
- [ ] `monitor::rows_match_answers`: replay relays answering `EOSE`, `CLOSED auth-required:` with an `AUTH` challenge, TCP refused, HTTP 502, HTTP 429 with `Retry-After`, and silence give the rows of `docs/spec/census.md#check-result`; `read` is `skip` `dependency` after a failed `open`
- [ ] `dial::both_families` on census rows: under replay mode `BrokenAaaa` every census `open` row has `tcp_v6 = port-closed`, `tcp_v4 = ok`, and `ms` equals `tcp_ms + tls_ms + upgrade_ms`
- [ ] `host::budget_enforced`: a replay host with 40 relays, both roles, 2 simulated hours: at most 12 new connections an hour per relay, 60 per host; the census interval of that host is 60 min
- [ ] `retry::pause_shared_by_roles` and `host::refused_wins`, census side: after a 429 with `Retry-After: 120` the census opens nothing to that host for 120 s; its relays get `skip` `monitor`
- [ ] `cycle::address_counts`: 6 replay relays on 2 addresses and 3 on an address of a test CDN ranges file: `census status` prints 9 relays on 2 addresses and 1 CDN address
- [ ] Part of `docs/EXIT.md#v0.3` row 11 (Census in the row 1 run): new connections per hour from `checks` at most 12 per relay, 60 per host (start values)
