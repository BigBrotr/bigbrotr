Title: config check prints what this installation serves and sends, so the operator reads it before access = "public"
Type: Feature
Milestone: v0.6
Lane: app
Depends on: #786, #797

**Goal.** One command answers "what will strangers get, and what protects my machine" before the change to public mode and after it.

**Context.** `docs/spec/config.md#config-check` (the block `exposed`: its lines in the example of the default file and in the example of the change to public mode, the three tests), `docs/spec/deploy.md#public` (step 2), `docs/spec/product.md#outbound`, `docs/spec/api.md#budget` and `#access` (the limits of an anonymous request, of one address and of all; the withheld kinds: what a token gets, and the one count that an anonymous reader gets). #786 brings the `[serve]` table, #797 the address quota, the global cap and the queues; the list of the withheld kinds and the number 3 come from the issue of the withheld kinds (plan #2292). Before this issue the facts are on a documentation page, with the defaults, not with the values of the file.

**Design.** `config::check` builds `exposed` from the checked file, the `.env` lines and the constants of serve: the access mode and the surfaces; the limits of one request, one address and all anonymous readers, read from the one definition that serve uses; that an event marked deleted, vanished or expired goes out without content; the lines `withheld`, the same at every level of the encrypted group: the 14 kinds, what goes to a token only, and the one count that goes to anyone (`nothing` with fewer than three collected relays); the relay interface; NIP-66 and NIP-85 publication; whether the `proxy` profile and `BIGBROTR_DOMAIN` are set. In private mode the block says `with a token only` and prints no anonymous limit. For the change `private → public` the `then` lines give the two `curl` checks of `deploy.md#public` with the domain of `.env`. The block is a field of `bigbrotr.config.check/1`. Out of scope: any new limit.

**Acceptance**
- [ ] `check::exposed_block_private`: the default file prints `pages, api` with `with a token only` and no anonymous limit
- [ ] `check::exposed_block_public`: the file of the example prints the block of `docs/spec/config.md#config-check`, line by line, in at most 80 columns
- [ ] `check::exposed_names_withheld_kinds`: with `access = "public"` the lines are the same for `encrypted = "lean"` and `"full"`, there is no warning, and `--strict` exits 0; with two listed relays the line says `nothing`
- [ ] `check::exposed_limits_are_those_of_serve`: each number of the block, the 14 kinds and the number 3 equal the constants that `serve` enforces
