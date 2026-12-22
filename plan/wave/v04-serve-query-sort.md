Title: query and the event list take sort, not order: one word for the order of a list in the CLI and the API
Type: Task
Milestone: v0.4
Lane: serve, app
Depends on: #682, #702

**Goal.** The order of a list is `--sort` in every command and `sort=` in every resource.

**Context.** `docs/spec/cli.md#rules` (one spelling per flag: `--sort`), `#command-tree` (`query … [--sort created|arrival]`), `#author-coverage-query`; `DECISIONS.md`, "One name for one thing on the command line". `relay list` and `stats id-checks` say `--sort` and their resources `sort=`; the event list alone says `order=created|arrival` (`docs/spec/api.md#arrival`, `#res-events`), and a flag takes the word of the API. #682 builds the parameter and the cursors in the query crate, #702 the `query` command.

**Design.** The parameter of the event list is `sort`, and a value is the name of a field: `created_at` and `arrived_ms`; the cursor binds it as it bound `order`. `bigbrotr query` takes `--sort`. `order` is refused as an unknown parameter (`400 invalid-filter`, exit 2 in the CLI), with no second name. The same pull request changes every consumer: the sections of `api.md` that name `order=` (`#arrival`, `#res-events`, the examples), `flow.md`, `data.md`, `docs/EXIT.md`, the row of `DECISIONS.md` that names it, `openapi.json`, the tests and the web templates that build such a link. Out of scope: the walk itself.

**Acceptance**
- [ ] `query::sort_parameter`: `sort=arrived_ms` walks by arrival and `sort=created_at` by `created_at`, each page equal to the page that `order=` gave before; `order=arrival` gives `400 invalid-filter`
- [ ] `query::sort_flag`: `bigbrotr query '{"kinds":[1]}' --sort arrived_ms --limit 2` prints the first page by arrival; `--order arrival` exits 2
- [ ] `openapi::event_list_has_sort`: `openapi.json` names the parameter `sort` on the event list and no parameter `order`
- [ ] `texts::no_order_parameter`: no string of `crates/*/src` and `docs/spec` holds `order=arrival`, `order=created` or `--order`
