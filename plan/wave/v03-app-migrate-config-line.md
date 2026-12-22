Title: migrate --dry-run prints the config line: the keys that this release adds and the keys of the file that this binary does not read
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2413

**Goal.** Before an upgrade, `migrate --dry-run` says which keys of `bigbrotr.toml` the new release adds and which keys of the file it no longer reads.

**Context.** `docs/spec/cli.md#migrate` (what the line `config` says; its example `config  new keys: [identity] · removed keys: none`), `#upgrade` (the next release only), `docs/spec/deploy.md#upgrade` (a removed key is an error that names the new key), the `Release:` lines of `docs/spec/config.md`. `bigbrotr.migrate/1` knows no key: its render test (`crates/bigbrotr/src/render/migrate.rs`, `examples_of_cli_md`) leaves the line of the example out.

**Design.** The release that added a key is a field of its row in `config::keys::KEYS` (#2413), the one table that the parser reads; there is no second table, so no key lacks a release. `new keys` are those of the minor version of this binary that the file does not write; a new table whose every key is new prints once, as `[identity]`. `removed keys` are the keys of the file that this binary does not read, each with the text of the error of `config check` that names its new form. The binary adds `config` (`new_keys`, `removed_keys`) to the document after the part of the store. A build between two releases (`0.4.0-next`) counts as the release 0.4. A key name with control characters prints inert. A file that cannot be read gives `config  not read`, and the rest of the plan prints.

**Acceptance**
- [ ] `config::key_releases`: every key and table that the parser reads has a release that the `Release:` lines of `docs/spec/config.md` name, and a key added to the parser with no release fails the build or the test
- [ ] `migrate::config_line`: a file with the unknown key `[collect] old_key`, read by a binary whose release adds a table that the file does not write, prints both names; `--json` holds both lists
- [ ] `migrate::config_line_none`: a file that writes every key of the release prints `config  new keys: none · removed keys: none`; an unreadable file prints `config  not read` and the plan, exit 0
- [ ] `render::migrate`: the test on the example of `docs/spec/cli.md#migrate` compares its line `config` too
