Title: status prints the copies and bytes that history received, its rate of the last hour, and about how many days are left with the host that sets the end
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect, core
Depends on: v03-app-history-range, v03-collect-recent-revisit, v03-store-collect-census-reads

**Goal.** The operator sees how far history is, when it ends and why.

**Context.** Today `status` prints `history 1,211 of 1,812 relays done` (`crates/bigbrotr/src/status/text.rs`). The rule: `docs/spec/deploy.md#history-days`, the `DECISIONS.md` row "The end of history is named". The part `collect` of the `governor` row: `docs/spec/flow.md#status` (shape `crates/bigbrotr/src/status/stages.rs`, struct `History`). `bigbrotr.status/1`: `crates/core/src/doc/status.rs`, `docs/spec/api.md#res-status`. Session columns: `docs/spec/data.md#sessions`; months left: `plan::left`. A cut recent walk: #v03-collect-recent-revisit. The sums: `Store::history_sums` (#v03-store-collect-census-reads).

**Design.** collect reads at its start, per relay and month, the sums of `found` (copies: an event counts once per relay that sent it), `bytes` and `pages` of its closed history sessions, then adds each closed session; it keeps the non-live bytes of the last 60 min. Per relay with history left: requests left = months left × its pages per closed month; bytes left likewise (low: the mean month; high: the largest; no closed month: the mean over all relays). `days_left` = the larger of the busiest host's requests left ÷ 25,920 a day and the bytes left ÷ the last-hour rate; `end` names that host, or `bandwidth`. `null` while collect has run under 1 h or no history is left. Also `recent_cut`: the relays whose recent walk collect cut in the last 24 h. Line: `history  1,211 of 1,812 relays done · 8.6 G copies and 9.1 TB received · 4.8 MB/s in the last hour · about 14 to 19 days left, set by nos.lol (18 requests a minute)`. Hostile, race and restricted cases: ClickHouse down at the start read (sums `null`, never 0), a session closed during that read (counted once), a restart.

**Acceptance**
- [ ] `stages::history_received` (real engines): two history sessions closed, collect stopped and started again, a third closed: the copies and bytes equal the test's own sums over `sessions`
- [ ] `stages::history_rate_last_hour`: with a test clock, 70 minutes of history bytes give the rate of the last 60 only
- [ ] `status::history_days_left`: on a fixture of relays, hosts, months left and closed months, `days_left` and `end` follow the rule (a host case and a bandwidth case), `null` in each case of the Design; valid against `status-1.json`
- [ ] `docs/spec/cli.md#status` and `docs/spec/api.md#res-status` give the line and the fields (Spec change lines), and the golden texts of the render pass

Harden-phase boxes: on #2116 (build first, 2026-12-21).
