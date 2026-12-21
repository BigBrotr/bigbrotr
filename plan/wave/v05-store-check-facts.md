Title: relay show gives the latest result of every check type, and relay show --checks the facts of each check row
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store, app
Depends on: #742, #728

**Goal.** `latest` of `bigbrotr.relay/1` holds the newest census result of each check type, and each item of `bigbrotr.checks/1` the facts of its row.

**Context.** `crates/store/src/lookup/relay.rs` `latest()` and `crates/store/src/lookup/evidence.rs` `Line::item()` set every v0.5 check field to `None` (PR #2216 of #742; its finding line on #2113 is placed here); #746 and #732 leave them out. Spec: `docs/spec/api.md#res-relay`, `docs/spec/census.md#check-result` (the `dns` lists say "no record" only in an `ok` row; `net` and `geo` rows keep their address in `ip`: this plan). Writers: #729, #738, #732. Types: #742; `certs`, `ip_info`: #728.

**Design.** One mapping from a census `checks` row, with its `certs` row (`ssl`) or `ip_info` row (`net`, `geo`, by `ip` and `ip_edition`), to its item and its `latest` entry; `relay check` of #748 uses it too. `latest` takes the newest census row (`method` below 128) of each type: by the relay; `dns` by the host; `ssl` by the host and the port of the URL; `net` and `geo` by the address of the newest `open` that reached one. A `skip` row with reason `disabled` or `no-database` is no row, so `write` (`retained`, `accepted`, `stored`) and `net`, `geo` can be `null`. A CDN address (`ip_info.cdn`) has `country` `null`, `cdn` and `edge` true. The NIP-11 fields: #v05-store-nip11-facts. Hostile, race and restricted cases: control characters in `server` are returned as stored; a row whose `certs` or `ip_info` row is not stored yet gives those fields `null`; a monitor-only installation gives the same `latest`. Out of scope: the text (#748), HTTP (#788), #v05-store-relay-health-alerts.

**Acceptance**
- [ ] `lookup::latest_every_type` (real engines): census rows of each type for a relay, its host (`ssl` on ports 443 and 8443) and its address, with `certs` and `ip_info` rows: each `latest` entry equals the newest row of its type and level, joined, by the test's own SQL
- [ ] `lookup::checks_every_type`: one row of each of the 11 census types: each item has the fields of its type, `null` for the others, valid under the `checks` schema
- [ ] `lookup::latest_absent_and_cdn`: no probe row and a `skip` `no-database` `net` row give `write` and `net` `null`; a CDN address gives `geo.country` `null`, `cdn` and `net.edge` true; a `dns` `fail` keeps its reason; an `ssl` row with no `certs` row gives `not_after_ms` `null`; a `write` `ok` keeps `after-auth`
- [ ] `relay::show_every_check` (the binary, real engines): `bigbrotr relay show <url> --json` and `--checks --json` print these documents, also with a monitor-only configuration
