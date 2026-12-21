Title: migrate --plan prints the config line: the keys that this release adds and the keys of the file that this binary does not read
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2157

**Goal.** Before an upgrade, `migrate --plan` says which keys of `bigbrotr.toml` the new release adds and which keys of the file it no longer reads.

**Context.** The rule of the line `config` (the paragraph "The line `config`" of `docs/spec/cli.md#migrate`, added by this plan) is not built: the store's `bigbrotr.migrate/1` knows no key. #2193 (it closes #2157) renders that document in `crates/bigbrotr/src/render/migrate.rs` and takes the line `config  new keys: [identity] · removed keys: none` out of the example, which its test `render::migrate::tests::examples_of_cli_md` reads, because the document has no `config` yet. Also `docs/spec/deploy.md#upgrade` (a removed key is an error that names the new key), `docs/spec/cli.md#upgrade` (the next release only), the `Release:` lines of `docs/spec/config.md`.

**Design.** One table in `crates/bigbrotr/src/config/`: each key and table with the release that added it, and the key list of the parser drawn from it, so no key lacks a release. `new keys` = the keys and tables of the release of this binary (its minor version) that the file does not write; `removed keys` = the keys of the file that this binary does not read, each with the error of `config check` that names its new form. The binary adds `config` (`new_keys`, `removed_keys`) to the document after the part of the store, and the text prints the line after the migration lines. The example of `docs/spec/cli.md#migrate` gets the line back there, and the sentence that lists what the text shows names it (`Spec change:`). Hostile, race, restricted: a key name with control characters (printed inert); a file that cannot be read (the line says "not read", the rest of the plan prints); a binary of a candidate build (`0.4.0-next`: the release 0.4).

**Acceptance**
- [ ] `config::key_releases`: every key and table that the parser reads has a release in the table, and a key added to the parser with no release fails the test
- [ ] `migrate_plan::config_line`: a file with an unknown key `[collect] old_key`, read by a binary whose release adds a key that the file does not write, prints both names, and `--json` holds both lists
- [ ] `render::migrate::tests::examples_of_cli_md` renders the example of `docs/spec/cli.md#migrate` with its `config` line, read at test time
- [ ] `migrate_plan::config_line_none`: a file that writes every key of the binary's release and no unknown key prints `config  new keys: none · removed keys: none`; an unreadable file prints `config  not read` and the plan
