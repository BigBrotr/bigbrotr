Title: token new, token list and token remove manage the tokens of serve, and open prints the link for this machine and for another one
Type: Feature
Milestone: v0.6
Lane: app
Depends on: #786, #791

**Goal.** An operator gives and takes back read access with one command each, and opens the web interface over SSH without the guide.

**Context.** `docs/spec/cli.md#short-commands` (the outputs and exit codes), `docs/spec/api.md#access` (the tokens file, read again on `SIGHUP`; the cookie, whose MAC covers the secret of the token), `docs/spec/security.md#secrets`. Today a token is a line added by hand, and the link of `open` does not open from another machine. #786 brings `open` and the serve secrets of `init`; #791 the token check and the cookie.

**Design.** The three commands read and write `secrets/serve_tokens` with mode 0600: in place, then fsync, never by rename, because Compose mounts the one file and serve would go on reading the old one. `new` makes a secret of 24 random bytes, refuses a name that exists or is not 1 to 32 characters of `a-z`, `0-9`, `-` and `_`, and prints the secret once with the login link. `list` prints names and limits. `remove` asks for the name and refuses the last token with the scope `ops`. `new` and `remove` end with `then: docker compose kill -s HUP serve`. `open` prints the link `on this machine` and the `ssh -L` line `from another machine, first`, for the `ops` token or `--token <name>`. `bigbrotr.token.new/1` holds the secret; no secret goes to a log or to `bigbrotr.tokens/1`. Out of scope: the scope of a token and the prefix `bbt_` (the issue of the token scopes).

**Acceptance**
- [ ] `token::new_list_remove`: `token new reader --rows-per-minute 200M` adds one line and prints its secret once; `token list` shows both tokens with their limits; `token remove reader --confirm=reader` deletes the line; the file keeps its inode and mode 0600
- [ ] `token::refusals`: a name that exists, a name with a space, a line end or `#`, and the removal of the last `ops` token exit 2; a name that is not there exits 4
- [ ] `token::works_after_hup` (serve runs with the file mounted as the release `compose.yaml` mounts it): the new token gets 200 on `/v1/meta` after `SIGHUP`; a removed token and its cookie get 401; a cookie of `reader` stays at 401 after `token remove reader` and `token new reader`
- [ ] `open::two_lines`: `open` prints the two lines of `docs/spec/cli.md#short-commands`; `open --token nope` exits 4
- [ ] `token::secret_never_logged`: with a marker as the secret, no log line and no `--json` of `token list` holds it
