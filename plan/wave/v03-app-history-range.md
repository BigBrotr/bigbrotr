Title: init and config check print the history download as a range of terabytes and of days at bandwidth, not the NIP-77 floor
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #615

**Goal.** A user who answers "all" learns before the install that history takes months, not 16 days: `init` and `config check` print the download of history as the mixed range of `docs/spec/deploy.md#sizing`, in terabytes and in days at `bandwidth`, from one function that `status` also uses.

**Context.** `docs/spec/deploy.md#sizing` (the table "History costs bandwidth once": the NIP-77 row 6.6 TB and 15.4 days is the floor; the mixed row, 37 to 74 TB and 85 to 170 days at 5 MB/s, is what the network of 2026-12 gives), `docs/spec/collect.md#traffic` (the model and the share f, 0.41 to 0.72, measured), `docs/spec/cli.md#init` (question 3 and the summary line `traffic`), `docs/spec/config.md#config-check` (the `traffic` line and the list of what it prints), `docs/spec/config.md#defaults` (row `bandwidth`). The risk review of 2026-12-21, risk 3, option 3. `init` is #615; the line of `config check` is in `crates/bigbrotr/src/render.rs`.

**Design.** `config::estimate::history_download(answers, seeds, bandwidth) -> Option<Range>`: the mixed row for f from 0.72 to 0.41, with the history events and copies per event that the NIP-77 row of `init` uses for the same answers; the bytes and, with a `bandwidth` above 0, the days. `None` with `since = "none"` and for listed URLs outside the seed list (`unknown until 24 h of collection`). `init` prints it after question 3 and in the summary, `config check` on its `traffic` line, `--json` of both as `estimate.history_download` with `bytes_low`, `bytes_high`, `days_low`, `days_high` (days `null` with no limit). Hostile and restricted cases: `bandwidth = "0"` (no days), `since = "none"` (no line), a duration of `since` (the share of the history events by the same rule as the disk estimate). Out of scope: `status` (#v03-status-history-progress, which calls this function).

**Acceptance**
- [ ] `estimate::history_download`: at the inputs of the table of `docs/spec/deploy.md#sizing` (1.4 G events, 35 copies per event) it gives its mixed row, 37 to 74 TB, 85 to 170 days at `"5MB/s"` and 21 to 43 at `"20MB/s"`; with `bandwidth = "0"` no days; with `since = "none"` none
- [ ] `config_check::history_download_line`: the `traffic` line of the default file equals the one of `docs/spec/config.md#config-check`, and a listed URL outside the seed list prints `unknown until 24 h of collection`
- [ ] `init::history_download_lines`: question 3 and the summary print the lines of the default session of `docs/spec/cli.md#init`, and `init --yes --json` holds `estimate.history_download`
