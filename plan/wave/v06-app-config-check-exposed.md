Title: config check prints what this installation serves and sends, so the operator reads it before access = "public"
Type: Feature
Milestone: v0.6
Lane: app
Depends on: #786, #797

**Goal.** One command answers "what do strangers get, and what protects my machine" before the change to public mode and after it.

**Context.** `docs/spec/config.md#config-check` (the block `exposed`: its rule, its lines in the example of the default file and in the example of the change to public mode, the tests), `docs/spec/deploy.md#public` (step 2), `docs/spec/product.md#outbound`, `docs/spec/api.md#access` (the one rule of `public` mode) and `#budget` (the limits). #786 brings the `[serve]` table, #797 the address quota, the global cap and the queues. Until then the facts are on a documentation page, with the defaults and not with the values of the file.

**Design.** `config::check` builds `exposed` from the checked file, the `.env` lines and the constants of serve: what goes to anyone and what needs a token; the limits of one request, of one address and of all anonymous readers, read from the one definition that serve uses; the relay interface; NIP-66 and NIP-85 publication; whether the `proxy` profile and `BIGBROTR_DOMAIN` are set. In `private` mode it is `pages, api    with a token only` and a line per interface that is on. For the change `private → public` the `then` lines give the two `curl` checks of `deploy.md#public` with the domain of `.env`. The block is a field of `bigbrotr.config.check/1`. The line `events`, with the value of `[collect] marked`, is #2452, for the same pull request when both can start. Ordinary cases: `surfaces = ["api"]` (the first line names `api` alone); no proxy (the line says so with `!`); an empty domain. Out of scope: any new limit.

**Acceptance**
- [ ] `check::exposed_block_private`: the default file prints `pages, api` with `with a token only` and no limit of an anonymous reader
- [ ] `check::exposed_block_public`: the file of the example prints the block of `config.md#config-check`, line by line but for the line `events` (#2452), in at most 80 columns, with no warning, and `--strict` exits 0
- [ ] `check::exposed_limits_are_those_of_serve`: each number of the block equals the constant that `serve` enforces, and the paths that need a token are those that the router marks so
