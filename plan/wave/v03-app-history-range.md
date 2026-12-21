Title: init and config check print the days of history with their cause, the request budget of the largest hosts, and the most bytes, not the NIP-77 floor
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #615

**Goal.** A user learns before the install how long history takes and what sets it: `init` and `config check` print about 20 to 33 days, set by the request budget of the largest hosts, and the most bytes of the download, never a number that bandwidth alone sets.

**Context.** `docs/spec/deploy.md#history-days` (the simulation of 2026-12-21: about 20 to 33 days at 5 MB/s and 18 to 30 at 20 MB/s, with one walk per endpoint and 4 history months; history uses 1 to 2.5 MB/s; the one estimate not read from the seed list) and the `DECISIONS.md` row "The end of history is named"; `docs/spec/deploy.md#sizing` (the mixed row, 37 to 74 TB: the most bytes). `docs/spec/cli.md#init` (question 3 and the summary line `traffic`), `docs/spec/config.md#config-check` (the `traffic` line and the list of what it prints), `docs/spec/config.md#defaults` (row `bandwidth`). The owner's decisions of 2026-12-21 (the risk review, risk 3; the history simulation). `init` is #615; the line of `config check` is in `crates/bigbrotr/src/render.rs`.

**Design.** `config::estimate::history_download(answers, seeds, bandwidth)`: the most bytes (the mixed row for the answers, as the disk estimate scales them) and the days, the range of `#history-days` for the bandwidth (the 20 MB/s range from `"20MB/s"` up, else the 5 MB/s range), with the cause "set by the largest hosts". With `since` a duration or a month, both scale by the share of the history events, as the disk estimate. Below `"5MB/s"` the days say "bandwidth can set the end"; `"0"` (no limit) takes the 20 MB/s range. `None` with `since = "none"`. `init` prints it after question 3 and in the summary, `config check` on its `traffic` line; `--json` of both as `estimate.history_download` with `bytes_low`, `bytes_high`, `days_low`, `days_high`, `cause`. A test reads the two ranges from `docs/spec/deploy.md#history-days`. Out of scope: `status` (#v03-status-history-progress).

**Acceptance**
- [ ] `estimate::history_download`: at the defaults it gives 20 to 33 days and 37 to 74 TB; at `"20MB/s"` 18 to 30 days; at `"2MB/s"` the bandwidth cause; with `since = "180d"` the scaled ranges; with `since = "none"` none; the ranges equal those of `#history-days`
- [ ] `config_check::history_download_line`: the `traffic` line of the default file equals the one of `docs/spec/config.md#config-check`
- [ ] `init::history_download_lines`: question 3 and the summary print the lines of the default session of `docs/spec/cli.md#init`, and `init --yes --json` holds `estimate.history_download`
