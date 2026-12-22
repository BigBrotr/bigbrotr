Title: A relay is named by its URL, its host or its number; relay check replaces relay probe; a confirmation names the whole command
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect

**Goal.** `bigbrotr relay show nos.lol` and `bigbrotr relay show 17` answer as the full URL does, and the relay commands have one name per action and one spelling per flag.

**Context.** `docs/spec/cli.md#grammar` (a relay reference), `#command-tree` (`relay check`, `relay sync`), `#relay` (the header line with the relay number, `relay block` outside a terminal, `--confirm` takes the host or the canonical URL, `--dry-run`, `relay normalize` in words). Seen on 2026-12-22: `status relay nos.lol` exits 2; logs name a relay by its number only and no command takes it; `relay probe` (`crates/bigbrotr/src/probe.rs`); `relay sync --window` (it parses and is not built: #1439 was closed as not planned); `relay block` outside a terminal prints `--confirm=nos.lol` alone; `relay normalize` prints `R2 R7`.

**Design.** One function `cli::relay_reference` reads the argument of `relay show`, `relay block`, `relay unblock`, `relay check`, `relay sync` and `status relay`: digits only are a `relay_id`, looked up in the registry (not there: exit 4); a text with no scheme is read as `wss://` and then goes through the URL rules. Each answer starts with the canonical URL and `relay <relay_id>`; `bigbrotr.relay/1` carries `relay_id`. `relay add` and `relay normalize` keep the strict form. `relay probe` becomes `relay check` with every consumer; its document keeps the name `bigbrotr.relay.probe/1`. `relay sync` takes `--month`, or `--since` with `--until`; `--window` goes. `cli::confirm` prints the whole command as the way forward and accepts the host or the canonical URL; `relay block --dry-run` prints the plan and exits 0. `relay normalize` prints each rule in words with its number. Out of scope: `relay alias`, the checks of v0.5.

**Acceptance**
- [ ] `relay::reference_forms` (real engines): `wss://nos.lol`, `nos.lol`, `NOS.lol/` and the `relay_id` of that relay give the same document from `relay show --json`; `relay show 999999` exits 4; `relay add nos.lol` is rejected as today
- [ ] `relay::header_names_url_and_number`: the first line of `relay show`, `status relay` and the question of `relay block` hold the canonical URL and `relay <relay_id>`
- [ ] `relay::check_replaces_probe`: `relay check <replay relay>` prints the class and `--json` prints `bigbrotr.relay.probe/1`; `relay probe` exits 2
- [ ] `cli::relay_sync_window_flags`: `--month 2026-11` and `--since 2026-11-01 --until 2026-11-30` give the same window; `--window` exits 2
- [ ] `relay::block_refusal_and_dry_run`: outside a terminal `relay block wss://nos.lol` prints `bigbrotr relay block wss://nos.lol --confirm=nos.lol`; `--confirm=wss://nos.lol` is accepted; `--dry-run` changes no registry row
- [ ] `relay::normalize_in_words`: `relay normalize 'wss://Relay.Example.org/'` prints `lower case (R2) · no final slash (R7)`
