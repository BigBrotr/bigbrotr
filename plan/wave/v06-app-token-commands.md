Title: token new, token list and token remove manage the tokens of serve, and open prints the link for this machine and for another one
Type: Feature
Milestone: v0.6
Lane: app
Depends on: #786, #791

**Goal.** An operator gives a person or a service read access with one command, takes it back with one, and opens the web interface over SSH without the guide.

**Context.** `docs/spec/cli.md#command-tree` and `#short-commands` (`token new|list|remove`, `open [--token <name>]`: the outputs and exit codes), `docs/spec/api.md#access` (the tokens file: `name secret rows-per-minute`, read again on `SIGHUP`; the login link and the cookie), `docs/spec/security.md#secrets` (the file rules). Before this issue a token is a line that the operator adds by hand (`printf 'ops %s unlimited\n' "$(openssl rand -hex 24)" >> secrets/serve_tokens`), and `open` prints one link that does not open from another machine. #786 brings `open` and the serve secrets of `init`; #791 the token check and the cookie.

**Design.** The three commands read and write `secrets/serve_tokens` in the install folder under the file rules, by rename, with mode 0600. `new` makes a secret of 24 random bytes, refuses a name that exists, and prints the secret once, the login link and the `Authorization: Bearer` form. `list` prints names and limits only. `remove` asks for the name (`--confirm=<name>` in a script) and refuses the last token. `new` and `remove` end with `then: docker compose kill -s HUP serve`. `open` prints the link `on this machine` and the `ssh -L` line `from another machine, first`, for the `ops` token or `--token <name>`; no secret goes to a log or to `--json` of `list` (`bigbrotr.tokens/1`). Out of scope: the scope of a token (`--ops`, the fourth field of a line) and the prefix `bbt_` of a secret, which the issue of the token scopes adds to these commands; a token page in the web interface.

**Acceptance**
- [ ] `token::new_list_remove`: `token new reader --rows-per-minute 200M` adds one line and prints its secret once; `token list` shows `ops` and `reader` with their limits and no secret; `token remove reader --confirm=reader` deletes the line; the file keeps mode 0600
- [ ] `token::refusals`: a name that exists exits 2; a name that is not there exits 4; the last token cannot be removed (exit 2)
- [ ] `token::works_after_hup` (serve running): the new token gets 200 on `/v1/meta` after `SIGHUP`; a removed token and its cookie get 401
- [ ] `open::two_lines`: `open` prints the two lines of `docs/spec/cli.md#short-commands`; `open --token nope` exits 4
- [ ] `token::secret_never_logged`: with a marker as the secret, no log line and no `--json` of `token list` holds it
