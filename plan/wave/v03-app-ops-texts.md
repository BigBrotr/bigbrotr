Title: doctor, backup, restore, prune, scrub, reconcile and key print in 80 columns, each mark first or last on its line
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, store-ops
Depends on: v03-app-status-first-screen

**Goal.** The texts of the care commands follow the four rules of the first screen, and their examples in `docs/spec/cli.md` are what the binary prints.

**Context.** `docs/spec/cli.md#first-screen`, `#doctor` (both examples have the new shape), `#backup`, `#prune`, `#key` (the block under `Built today:`, which `key::tests::texts_follow_the_spec_examples` reads), `#short-commands`. The renderers are `render::ops` and its parts in `crates/bigbrotr/src/render.rs`; the documents come from `crates/store/src/ops/`. Today a `doctor` line ends each clause with its mark and is up to 118 columns wide; the examples of `backup run`, `backup verify`, `restore` and `prune` have lines of up to 141 columns and no render test. #v03-app-status-first-screen brings the comparison line by line and `render::first_screen_fits`.

**Design.** Each renderer prints its document in at most 80 columns: a label, then the mark of the line when the line carries a check (`✓`, `!`, `✗`; none for a line of facts), then the values, which wrap under their first column; a problem of `doctor` is a block with `ways forward` and whole commands. A progress line is the bar, the count and the share, then the rate and the time left on the next line. The same pull request redraws the examples of `cli.md#backup`, `#prune` and `#key` (the path of `key import` becomes `./registered.nsec`, a path that the `cli` service sees; the note of a new key ends `docker compose up -d --force-recreate collect census`: a new content of a secret file changes no Compose definition) and the lines of `#short-commands` that show output, removes the line `Built today:` of `#key`, and keeps one render test per example. No field of a document changes. Out of scope: the flags of these commands (#v03-store-ops-operator-flags), `migrate` (#v03-store-schema-migrate-dry-run), the read commands (#v03-app-read-texts).

**Acceptance**
- [ ] `render::doctor_of_cli_md`: the document of `cli.md#doctor` renders to its example, line by line; the problem document renders to the second example
- [ ] `render::backup_restore_prune_of_cli_md`: the documents of `backup run`, `backup verify`, `backup list`, `restore` and `prune --before` render to their examples
- [ ] `render::first_screen_fits` holds for every text of `render::ops`, with a table name of 40 characters and counts of 13 digits
- [ ] `key::tests::texts_follow_the_spec_examples`: the texts of `key show`, `key new identity` and `key import identity` equal the redrawn blocks of `cli.md#key`; the note of `key new identity` holds `--force-recreate collect census`
- [ ] `render::doctor_in_a_pipe`: `doctor` in a pipe prints `ok`, `warning:` and `error:` in place of the marks, one line per check
