Title: config check prints what this installation serves and sends, so the operator reads it before access = "public"
Type: Feature
Milestone: v0.6
Lane: app
Depends on: #786

**Goal.** One command answers "what will strangers get, and what protects my machine" before the change to public mode and after it.

**Context.** `docs/spec/config.md#config-check` (the block `exposed`, the example of the change to public mode, the three tests), `#errors` (the warning `public-serves-encrypted-content`), `docs/spec/deploy.md#public` (step 2), `docs/spec/product.md#outbound` (the table of what leaves and what is served), `docs/spec/api.md#budget` and `#access` (the limits of an anonymous request, of one address and of all). #786 brings the `[serve]` table into the configuration. Before this issue the facts are on a documentation page, with the defaults, not with the values of the file.

**Design.** `config::check` builds `exposed` from the checked file, the `.env` lines and the constants of serve: the access mode and the surfaces; the limits of one request, one address and all anonymous readers, read from the one definition that serve uses; that an event marked deleted, vanished or expired goes out without content; the level of the encrypted group, with `!` and the warning when the level is `full` and the mode is `public`; the relay interface; NIP-66 and NIP-85 publication; whether the `proxy` profile and `BIGBROTR_DOMAIN` are set. In private mode the block says `with a token only` and prints no anonymous limit. For the change `private → public` the `then` lines give the two `curl` checks of `deploy.md#public` with the domain of `.env`. The block is a field of `bigbrotr.config.check/1`. Out of scope: any new limit, a key that holds back a kind in public mode.

**Acceptance**
- [ ] `check::exposed_block_private`: the default file prints `pages, api` with `with a token only` and no anonymous limit
- [ ] `check::exposed_block_public`: the file of the example prints the block of `docs/spec/config.md#config-check`, line by line, in at most 80 columns
- [ ] `check::exposed_names_stored_encrypted_content`: `encrypted = "full"` with `access = "public"` gives the line with `!`, the warning `public-serves-encrypted-content`, exit 0, and exit 3 with `--strict`
- [ ] `check::exposed_limits_are_those_of_serve`: each number of the block equals the constant that `serve` enforces
