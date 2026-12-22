Title: migrate --dry-run replaces migrate --plan
Type: Task
Labels: critical
Milestone: v0.3
Lane: store-schema, app, deploy

**Goal.** "Print the plan and apply nothing" has one flag name in every command: `--dry-run`.

**Context.** `docs/spec/cli.md#rules` (one spelling per flag; `--dry-run` on every command that changes data), `#migrate` (the flag, the example whose prompt still says `--plan` because `crates/bigbrotr/src/render/migrate.rs` reads it), `#upgrade` and `docs/spec/deploy.md#upgrade` (the steps); `DECISIONS.md`, "One name for one thing on the command line". `prune`, `relay sync`, `export`, `refetch` and `census discover` say `--dry-run`; only `migrate` says `--plan` (`crates/store/src/migrations/`, the arguments of `StoreCmd::Migrate`).

**Design.** The flag of `migrate` is `--dry-run`, with the same behaviour: it prints each pending migration with its type, rows, disk needed and estimate, takes no schema lock and runs no user step. `--plan` goes with no second name. The same pull request changes every consumer: the field of the arguments, the render test and the prompt of the example of `cli.md#migrate`, the texts that name the flag (`migrate` itself, `upgrade`, the refusal of `--confirm`), `tests/upgrade/` and the scripts of `deploy/staging/`; `tests/acceptance/` is the owner's (#v03-owner-acceptance-new-names). Out of scope: what a plan says of each migration (the `later` issue #2184).

**Acceptance**
- [ ] `migrate::dry_run_applies_nothing` (real engines, one pending migration): `migrate --dry-run` prints the plan of `cli.md#migrate` and the ledgers of both engines are unchanged; `migrate --plan` exits 2
- [ ] `render::migrate`: the document of `cli.md#migrate` renders to the example under the prompt `$ ./bigbrotr migrate --dry-run`
- [ ] `texts::no_old_migrate_flag`: no string of `crates/*/src`, `docs/spec`, `deploy/` and `tests/upgrade/` holds `migrate --plan`, and the line `Built today:` of `cli.md#migrate` is gone
