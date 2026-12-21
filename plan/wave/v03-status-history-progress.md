Title: status prints what history has received, its rate of the last hour and about how many days are left
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect, core
Depends on: v03-app-history-range

**Goal.** The operator sees how far history is and when it ends: `status` and `status --json` give the bytes and copies that history received, its rate of the last hour and about how many days are left.

**Context.** Today `status` prints `history 1,211 of 1,812 relays done` (`crates/bigbrotr/src/status/text.rs`), while the relays that are left hold most of the events. The risk review of 2026-12-21, risk 3, option 3; `docs/spec/deploy.md#sizing` (85 to 170 days at 5 MB/s). The part `collect` of the `governor` row: `docs/spec/flow.md#status` (shape `crates/bigbrotr/src/status/stages.rs`, struct `History`; collect fills it at its 10 s tick). `bigbrotr.status/1`: `crates/core/src/doc/status.rs`, `docs/spec/api.md#res-status`. `bytes` and `found` of a session: `docs/spec/data.md#sessions`. The range: `config::estimate::history_download` of #v03-app-history-range.

**Design.** collect reads once at its start the sums of `bytes` and `found` of the closed `req` and `neg` sessions, adds each session it closes, and keeps the non-live bytes of the last 60 min (60 counts of a minute). It writes `received_bytes`, `received_copies` and `bytes_per_s_1h` into `History`, and `days_left` (`low`, `high`): the range of the answers less `received_bytes`, over that rate; `null` while collect has run less than 1 h, the rate is 0, no history work is left, the answers have no range, or `received_bytes` passed its high end (the text then says `past the estimate`). `status` prints one line: `history  1,211 of 1,812 relays done · 9.1 TB and 3.2 G copies received · 4.8 MB/s in the last hour · about 61 to 142 days left`. Hostile, race and restricted cases: ClickHouse down at the start read (the sums stay `null`, never 0, until a tick reads them), a session closed during that read (counted once), a restart. Out of scope: rates per relay.

**Acceptance**
- [ ] `stages::history_received_survives_restart` (real engines): two history sessions closed, collect killed (SIGKILL) and started again, a third closed: `received_bytes` and `received_copies` equal the test's own sums over `sessions`
- [ ] `stages::history_rate_last_hour`: with a test clock, 70 minutes of history bytes give the rate of the last 60 only
- [ ] `status::history_days_left`: `days_left` follows the formula and is `null` in each case of the Design; `status --json` is valid against the committed `status-1.json`
- [ ] With ClickHouse stopped at the start of collect, the two sums are `null` and the text prints `not read`
- [ ] `docs/spec/cli.md#status` and `docs/spec/api.md#res-status` give the line and the fields (Spec change lines), and the golden texts of the render pass
