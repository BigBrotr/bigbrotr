Title: status <part> replaces --stages, --why and census status, and rebuild replaces maintain rebuild
Type: Task
Milestone: v0.3
Lane: app, census

**Goal.** The detail of one part of the installation is `bigbrotr status <part>`, and `bigbrotr rebuild <table>` is a command of its own, with no second name for either.

**Context.** `docs/spec/cli.md#command-tree`, `#status` ("Parts"), `#rebuild`, `#rules` ("One name for one thing"); `DECISIONS.md`, "One name for one thing on the command line". Today: `status --stages`, `status --why credit|disk`, `status relay <url>` (`crates/bigbrotr/src/cli/mod.rs`, `StatusArgs`, `Why`), `census status` (`crates/census/src/lib.rs`, `CensusCmd`; the document in `crates/census/src/status.rs`), `maintain rebuild` (`MaintainCmd`). The alert rules carry `bigbrotr status --why …` in their `fix` (`crates/bigbrotr/src/alerts/`), and a gate test compares them with the rows of `docs/spec/flow.md#alerts`.

**Design.** `status` takes the parts `collect` (was `--stages`), `history` (was `--why credit`), `disk` (was `--why disk`), `relay <relay>` and `census` (was `census status`); `relays` and `backup` come with #637. `rebuild <table>` moves to the top level. The parts are documents of the family `status` (`bigbrotr.status.collect/1`, `bigbrotr.status.history/1`, `bigbrotr.status.disk/1`, `bigbrotr.status.census/1`); the rename of a command renames no other document, so `rebuild --json` prints `bigbrotr.maintain.rebuild/1` as before. No old name stays as a flag, a command or a hidden second name (`docs/spec/README.md#no-trail`): the suggestion of the parser covers a slip. The same pull request changes every consumer: the `fix` of each rule and its row in `docs/spec/flow.md#alerts`, the examples of `flow.md#status`, `census.md#reading` and `collect.md`, the comment of `data.md` that names `status --stages`, `deploy/` and `tests/`. A role started on a terminal prints first `this runs the <role> role until Ctrl-C; in an installation Compose runs it`. Out of scope: `census discover` (v0.5), the first screen (#v03-app-status-first-screen).

**Acceptance**
- [ ] `cli::status_parts_parse`: `status collect`, `status history`, `status disk`, `status relay <relay>` and `status census` parse; `status --stages`, `status --why disk`, `census status` and `maintain rebuild id_index` exit 2
- [ ] `status census --json` prints `bigbrotr.status.census/1` with the fields of `docs/spec/census.md#reading`, and `bigbrotr schema json status census` prints its schema
- [ ] `alerts::rules_match_spec` passes with `bigbrotr status disk` and `bigbrotr status history` in the `fix` cells of `docs/spec/flow.md#alerts`
- [ ] `rebuild id_index` rebuilds the locator as `maintain::rebuild` did, and `--json` prints `bigbrotr.maintain.rebuild/1`
- [ ] `git grep -n -e "--why" -e "--stages" -e "census status" -e "maintain rebuild" -- crates docs deploy tests` finds no command by an old name
