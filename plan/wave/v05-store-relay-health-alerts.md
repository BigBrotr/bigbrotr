Title: relay show gives the last 30 days of health_days and the census alert facts of the certificate and of the NIP-11 document
Type: Feature
Labels: critical
Milestone: v0.5
Lane: store
Depends on: v05-store-check-facts

**Goal.** `health_days` of `bigbrotr.relay/1` holds the last 30 closed UTC days of the relay from `relay_health_day`, and `alerts` adds the census facts `CertificateExpiring` and `Nip11Changed`.

**Context.** `docs/spec/api.md#res-relay` (`health_days`, `null` before v0.5; `alerts`), `docs/spec/census.md#reading` (the two census facts: names, `since_ms` and `value`, this plan), `docs/spec/data.md#census-derived` (`relay_health_day`, written by #733; the table and `bb.relay_health_day` come from #728). `crates/store/src/lookup/relay.rs` sets `health_days: None`, and its `alerts()` has the two rules of v0.3 only. #746 names every v0.5 field of the relay document in its Goal, but no box of it reads these; #810 and #748 show them.

**Design.** `health_days` reads the relay's days in `bb.relay_health_day`: the 30 UTC days before the day of the read, one item per stored day, in day order; a day with no row is absent; `[]` for a relay with no day yet, `null` for an alias (no measurements). The census facts come after the rules in `alerts()`: `CertificateExpiring` from `latest.ssl` of #v05-store-check-facts, `Nip11Changed` from the relay's `nip11` rows by `doc_norm`. Hostile, race and restricted cases: a row whose outcomes do not add up to `rounds` gives the problem of the lookup, never a corrected count; a day that ends during the read is absent until its row exists; an expired self-signed certificate fires with a `since_ms` in the past; a first document, or a volatile one whose `doc_norm` stays, fires nothing. Out of scope: the text (#748), the web strip (#810).

**Acceptance**
- [ ] `lookup::health_days` (real engines): 35 days of rows with two days missing: `health_days` holds the 30 days before the day of the read that have a row, in order, each equal to its row by the test's own SQL; the row of the current day is not shown; a relay with no row gives `[]`, an alias `null`; a row whose outcomes do not add up gives the problem of the lookup
- [ ] `lookup::certificate_expiring`: `ssl` rows whose certificates expire in 15 days, in 13 days and 2 days ago: the first gives no alert, the others `CertificateExpiring` with `since_ms` `not_after_ms` minus 14 days and `value` the day of `not_after_ms`, after `SoleSourceHigh` and `ListedRelayDown` when they fire
- [ ] `lookup::nip11_changed`: `nip11` rows with `doc_norm` A, A, B, B 3 h ago: `Nip11Changed` with `since_ms` the first B row and `value` its `doc`; with B 25 h ago, none; one document ever, none; a new `doc` each hour with one `doc_norm`, none
