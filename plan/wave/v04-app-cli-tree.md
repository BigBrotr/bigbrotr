Title: The app-owned v0.4 commands parse, and the binary joins JobsCmd of the jobs crate
Type: Feature
Milestone: v0.4
Lane: app
Locks: deps
Depends on: #553, v04-data-jobs-runner

Replaces: #680

**Goal.** `bigbrotr` parses every app-owned command that `docs/spec/cli.md#command-tree` gives for v0.4 and joins `JobsCmd` of `crates/jobs` into its tree, so that the read, io and alias issues fill handlers that already exist.

**Context.** The app-owned v0.4 rows of `docs/spec/cli.md#command-tree`: `author <hex|npub|nprofile>`, `coverage [--by relay|month] [--relay] [--since] [--until] [--month]`, `query '<NIP-01 filter>' [--limit] [--cursor] [--order created|arrival] [--count]`, `stats events|replication|active-authors|deletions|overlap` and `stats relay <url>` with `--since`, `--until`, `--month`, `--kinds`, `--period`, `--count-by`, `--as-of`, `--limit`, `--cursor` (`stats delay` is v0.5), and `relay alias <url> --of <url>|--none`. Grammar: `docs/spec/cli.md#author-coverage-query`, `#stats`. `JobsCmd` and its empty `IoCmd` come from #v04-data-jobs-runner; #712 and #v04-io-import-run fill `export` and `import` there; `prune --import` is `OpsCmd` (#720); `maintain rebuild <table>` of a statistics table is #v04-app-maintain-rebuild. The v0.3 tree and the exit code mapping: #553.

**Design.** App-owned args in `crates/bigbrotr/src/cli/`: `author`, `coverage`, `query`, `stats`, `relay alias`; each handler is a stub that its issue fills (#702, #705). `JobsCmd` is flattened into the top level, so `crates/bigbrotr/Cargo.toml` gains `bigbrotr-jobs` (the `deps` lock). `stats delay` parses and exits 2 with "from v0.5". Out of scope: every implementation, the renderers, the args inside `JobsCmd` and `OpsCmd`.

**Acceptance**
- [ ] `cli::v04_tree`: each app-owned v0.4 row of `docs/spec/cli.md#command-tree` parses with every flag it names; `bigbrotr stats delay` exits 2 and names v0.5
- [ ] `cli::stats_flags`: `--as-of` takes an insert day (`YYYY-MM-DD`) and refuses any other form with exit 2; `--count-by` takes `seen_at_any_time` and `content_groups` and refuses `held_at_last_audit` with exit 2 at v0.4
- [ ] `cli::alias_args`: `relay alias <url>` with neither or both of `--of` and `--none` exits 2 before any engine call
- [ ] `bigbrotr --help` lists `author`, `coverage`, `query`, `stats` and each command of `JobsCmd`; `bigbrotr relay --help` lists `alias`
