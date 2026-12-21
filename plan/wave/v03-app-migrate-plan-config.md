Title: migrate --plan prints the config line: the keys that this release adds and the keys of the file that this binary does not read
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2157

**Goal.** Before an upgrade, `migrate --plan` says which keys of `bigbrotr.toml` the new release adds and which keys of the file it no longer reads.

**Context.** The rule of the line `config` (`docs/spec/cli.md#migrate`, added by this plan) is not built: `bigbrotr.migrate/1` knows no key. #2193 (it closes #2157) renders that document in `crates/bigbrotr/src/render/migrate.rs`; its test `render::migrate::tests::examples_of_cli_md` reads the example and leaves out the line `config  new keys: [identity] · removed keys: none`, naming this issue, because the document has no `config` yet. Also `docs/spec/deploy.md#upgrade` (a removed key is an error naming the new key), `docs/spec/cli.md#upgrade` (the next release only), the `Release:` lines of `docs/spec/config.md`.

**Design.** One table in `crates/bigbrotr/src/config/`: each key and table with the release that added it, and the key list of the parser drawn from it, so no key lacks a release. `new keys` = the keys and tables of the release of this binary (its minor version) that the file does not write; `removed keys` = the keys of the file that this binary does not read, each with the error of `config check` that names its new form. The binary adds `config` (`new_keys`, `removed_keys`) to the document after the part of the store, and the text prints the line after the migration lines. The example keeps the line there (puts it back, if it is gone), the sentence "The text shows the fields of `bigbrotr.migrate/1`" names `config` (`Spec change:`), and `examples_of_cli_md` stops leaving the line out. Hostile, race, restricted: a key name with control characters (printed inert); a file that cannot be read ("not read", the rest prints); a binary of a candidate build (`0.4.0-next`: the release 0.4).

**Acceptance**
- [ ] `config::key_releases`: every key and table that the parser reads has a release in the table, and a key added to the parser with no release fails the test
- [ ] `migrate_plan::config_line`: a file with an unknown key `[collect] old_key`, read by a binary whose release adds a key that the file does not write, prints both names, and `--json` holds both lists
- [ ] `render::migrate::tests::examples_of_cli_md` compares the whole example of `docs/spec/cli.md#migrate`, its `config` line included, read at test time
- [ ] `migrate_plan::config_line_none`: a file that writes every key of the binary's release and no unknown key prints `config  new keys: none · removed keys: none`; an unreadable file prints `config  not read` and the plan
