Title: status <part> replaces --stages, --why and census status
Type: Task
Labels: critical
Milestone: v0.3
Lane: app, core, census, collect, store, store-ops, store-schema

**Goal.** The detail of one part of the installation is `bigbrotr status <part>`, with no second name.

**Context.** `docs/spec/cli.md#command-tree`, `#status` ("Parts"), `#rules` ("One name for one thing"); `DECISIONS.md`, "One name for one thing on the command line". Today: `status --stages`, `status --why credit|disk`, `status relay <url>` (`crates/bigbrotr/src/cli/mod.rs`, `StatusArgs`, `Why`) and `census status` (`crates/census/src/lib.rs`, `CensusCmd`; the document in `crates/census/src/status.rs`, its rows in `crates/store/src/census.rs`); the types and the committed schema are in `crates/core/src/doc/status.rs` and `crates/core/schemas/status-1.json`, the stages in `crates/bigbrotr/src/collect/stages.rs`. The alert rules carry `bigbrotr status --why …` in their `fix` (`crates/bigbrotr/src/alerts/`), and `alerts::tests::rules_match_spec` compares them with the rows of `docs/spec/flow.md#alerts`; the texts of `crates/store/src/ops/` name the old forms too.

**Design.** `status` takes the parts `collect` (was `--stages`), `history` (was `--why credit`), `disk` (was `--why disk`), `relay <relay>` and `census` (was `census status`); `relays` and `backup` come with #637. The parts are documents of the family `status` (`bigbrotr.status.collect/1`, `bigbrotr.status.history/1`, `bigbrotr.status.disk/1`, `bigbrotr.status.census/1`), by the one rule of `cli.md#status`, "The document": a part of `status` takes the family name, and no other rename of a command renames a document. No old name stays as a flag, a command or a hidden second name (`docs/spec/README.md#no-trail`). The same pull request changes every consumer: the `fix` of each rule and its cell in `flow.md#alerts` (with the line `Built today:` above the table), the comment that names `status --stages` in the DDL of `data.md#postgresql` and in the schema file of PostgreSQL (the settled-DDL tests compare the two), `deploy/`, and the tests. A role started on a terminal prints first `this runs the <role> role until Ctrl-C; in an installation Compose runs it`. Out of scope: `tests/acceptance/` (the owner's: #v03-owner-acceptance-new-names), `rebuild` (#v03-app-rebuild-command), the screens (#v03-app-status-first-screen, #v03-app-status-collect-screen).

**Acceptance**
- [ ] `cli::status_parts_parse`: `status collect`, `status history`, `status disk`, `status relay <relay>` and `status census` parse; `status --stages`, `status --why disk` and `census status` exit 2
- [ ] `status::census_part_document`: `status census --json` prints `bigbrotr.status.census/1` with the fields of `docs/spec/census.md#reading`, and `schema json status.census` its schema
- [ ] `alerts::rules_match_spec` passes with `bigbrotr status disk`, `bigbrotr status history` and `bigbrotr status collect` in the `fix` cells of `docs/spec/flow.md#alerts`
- [ ] `cli::role_on_a_terminal_says_so`: `bigbrotr census` with stderr on a terminal prints the line of the role first
- [ ] `texts::no_old_status_name`: no string of `crates/*/src`, `docs/spec` and `deploy/` holds `--why`, `--stages` or `census status`
