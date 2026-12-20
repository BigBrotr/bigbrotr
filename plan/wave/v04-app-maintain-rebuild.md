Title: bigbrotr maintain rebuild runs a statistics table through jobs::stats::rebuild
Type: Feature
Milestone: v0.4
Lane: app
Depends on: v04-app-cli-tree, v04-data-rebuild-run, v04-store-canon-decisions, #1831

Replaces: #699

**Goal.** `bigbrotr maintain rebuild <table> [--drop-removed]` rebuilds a table of the first statistics set through `jobs::stats::rebuild::run`, beside the locators that #1831 wires, so that the user can rebuild a statistics table and reload the relay map (#705 undoes an alias with it).

**Context.** `docs/spec/cli.md#rebuild` (the progress lines, the last line, the exit codes, the job lock `rebuild:<table>`, the governor between months, `--drop-removed`); `docs/spec/data.md#canonical` reload trigger 3 (a rebuild of a relay statistics table asked by the user reloads the map); `docs/spec/statistics.md#rebuild`. Today `MaintainCmd::Rebuild { table, drop_removed }` parses (`crates/bigbrotr/src/cli/args.rs`) and #1831 sends a locator to `store::ops::rebuild`; a statistics table is the data lane's (#v04-data-rebuild-run), which `crates/bigbrotr` reaches through the crate that #v04-app-cli-tree joins. A record table or an unknown name exits 2.

**Design.** The handler of `maintain rebuild` sends a locator to `store::ops::rebuild` and a statistics table to `jobs::stats::rebuild::run`, one name list from both. For a table with a relay column it takes the job lock `rebuild:<table>` first, then reloads the map when changes wait (`canon::pending`, then `canon::reload`, #v04-store-canon-decisions), so the rebuild that the reload makes due is this one, not maintain's. Out of scope: the rebuild itself, the triggers of maintain (#v04-app-maintain-jobs).

**Acceptance**
- [ ] `maintain rebuild relay_day` prints one progress line per month and the last line of `docs/spec/cli.md#rebuild`, exits 0, and `relay_day` equals a build from the record by the test's own SQL
- [ ] `maintain rebuild relay_day` with `bulk = pause` and collect running starts no month until a fresh `may_start` row
- [ ] `maintain rebuild relay_day --drop-removed` after `prune --before` of a month leaves no row of that month; without the flag its rows stay
- [ ] `maintain rebuild relay_day` after `canon::alias(A, B)` writes the next map version, reloads it, and counts A under B; `maintain rebuild kind_day` reloads nothing
- [ ] A second `maintain rebuild relay_day` while another process holds `rebuild:relay_day` exits non-zero and changes nothing; `maintain rebuild events` exits 2
