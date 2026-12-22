Title: relay check replaces relay probe, relay sync takes --month or --since and --until, and a confirmation names the whole command
Type: Task
Labels: critical
Milestone: v0.3
Lane: app, collect
Depends on: v03-app-relay-reference

**Goal.** The relay commands have one name per action and one spelling per flag, and a refusal says the command to run.

**Context.** `docs/spec/cli.md#command-tree` (`relay check`, `relay sync`), `#relay` (the paragraph on `relay check` and `relay sync`, the example of `relay block` outside a terminal, `--confirm` takes the host or the canonical URL, `--dry-run`, `relay normalize` in words), `#rules` (`--dry-run` on every command that changes what is collected), `docs/spec/collect.md#class`. Today: `relay probe` (`crates/bigbrotr/src/probe.rs`, the document `bigbrotr.relay.probe/1`), `relay sync --window` (`cli::parse_window`; the handler is #1439), `relay block` outside a terminal prints the fix `--confirm=nos.lol` alone, and `relay normalize` prints `clearnet · R2 R7`.

**Design.** `relay probe` becomes `relay check` with every consumer (the command, the module name, the tests, `collect.md`); the document keeps its name, `bigbrotr.relay.probe/1`; v0.5 adds the census checks to the same command (#748). `relay sync` takes `--month`, or `--since` with `--until`, by the parsers of the other commands; `--window` goes. `cli::confirm` prints the whole command with its flag as the way forward, and accepts the host or the canonical URL. `relay block --dry-run` prints the lines above the question and exits 0. `relay normalize` prints each rule that applied in words with its number. No old name stays. Out of scope: `relay alias` (v0.4), the checks of v0.5.

**Acceptance**
- [ ] `relay check wss://<replay relay>` prints the class as `relay probe` did, `--json` prints `bigbrotr.relay.probe/1`, and `relay probe` exits 2
- [ ] `cli::relay_sync_window_flags`: `--month 2026-11` and `--since 2026-11-01 --until 2026-11-30` give the same window; `--window` exits 2; `--since` alone exits 2
- [ ] `relay::block_refusal_names_the_command`: outside a terminal `relay block wss://nos.lol` exits 2 and prints `bigbrotr relay block wss://nos.lol --confirm=nos.lol`; `--confirm=wss://nos.lol` is accepted too
- [ ] `relay::block_dry_run_changes_nothing`: `relay block <relay> --dry-run` prints the plan, exits 0, and the registry row is unchanged
- [ ] `relay normalize 'wss://Relay.Example.org/'` prints `lower case (R2) · no final slash (R7)` with the words of `docs/spec/census.md#url-rules`
