Title: migrate --plan prints the config line: the keys that this release adds and the keys of the file that this binary does not read
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2157

**Goal.** Before an upgrade, `migrate --plan` says which keys of `bigbrotr.toml` the new release adds and which keys of the file it no longer reads.

**Context.** The `config` line of the example of `docs/spec/cli.md#migrate` (`config  new keys: [identity] · removed keys: none`) and its rule (the paragraph "The line `config`", added by this plan) are not built: `render::migrate` (`crates/bigbrotr/src/render.rs:411-440`) prints the `bigbrotr.migrate/1` of the store, which knows no key. #2157 (in flight) makes the text print the pending migrations, the backup and the rewrites. `docs/spec/deploy.md#upgrade` (a removed key is an error that names the new key), `docs/spec/cli.md#upgrade` (the next release only), the `Release:` line of each section of `docs/spec/config.md`.

**Design.** One table in `crates/bigbrotr/src/config/`: each key and table with the release that added it, and the key list of the parser drawn from it, so no key lacks a release. `new keys` = the keys and tables of the release of this binary (its minor version) that the file does not write; `removed keys` = the keys of the file that this binary does not read, each with the error of `config check` that names its new form. The binary adds `config` (`new_keys`, `removed_keys`) to the document after the part of the store, and the text prints the line. Hostile, race and restricted cases: a key name with control characters (printed inert); a file that cannot be read (the line says "not read", the rest of the plan prints); a binary of a candidate build (`0.4.0-next`: the release 0.4).

**Acceptance**
- [ ] `config::key_releases`: every key and table that the parser reads has a release in the table, and a key added to the parser with no release fails the test
- [ ] `migrate_plan::config_line`: a file with an unknown key `[collect] old_key`, read by a binary whose release adds a key that the file does not write, prints both names, and `--json` holds both lists
- [ ] `migrate_plan::config_line_none`: a file that writes every key of the binary's release and no unknown key prints `config  new keys: none · removed keys: none`; an unreadable file prints `config  not read` and the plan
