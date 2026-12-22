Title: token new, token list and token remove manage the tokens of serve
Type: Feature
Milestone: v0.6
Lane: app
Depends on: #786, #791

**Goal.** An operator gives and takes back read access with one command each.

**Context.** `docs/spec/cli.md#short-commands` (the outputs and exit codes), `docs/spec/api.md#access` (the tokens file: `name secret rows-per-minute scope`, read again on `SIGHUP`; the cookie, whose MAC covers the secret of the token), `docs/spec/security.md#secrets`. Without this issue a token is a line added by hand. #786 writes the first token and builds `open`; #791 reads the four fields and enforces the scope.

**Design.** The three commands read and write `secrets/serve_tokens` with mode 0600: in place, then fsync, never by rename, because Compose mounts the one file and serve would go on reading the old one. The parser of a line is that of #791. `new` makes a secret of `bbt_` and 48 hex characters, with the scope `read`, or `ops` with `--ops`; it refuses a name that exists or is not 1 to 32 characters of `a-z`, `0-9`, `-` and `_`, and prints the secret once with the login link and the header form. `list` prints name, quota and scope. `remove` asks for the name and refuses the last token with the scope `ops`. `new` and `remove` end with `then: docker compose kill -s HUP serve`. `bigbrotr.token.new/1` holds the secret; no secret goes to a log or to `bigbrotr.tokens/1`. Ordinary cases: a file that ends with no line end; a comment line (kept as it is); a line that does not parse (exit 2 with its number, nothing written). Out of scope: `open` (#786).

**Acceptance**
- [ ] `token::new_list_remove`: `token new reader --rows-per-minute 200M` adds one line with the scope `read` and prints its secret once; `token list` shows both tokens with quota and scope; `token remove reader --confirm=reader` deletes the line; the file keeps its inode and mode 0600
- [ ] `token::refusals`: a name that exists, a name with a space, a line end or `#`, and the removal of the last `ops` token beside a `read` token exit 2; a name that is not there exits 4
- [ ] `token::works_after_hup` (serve runs with the file mounted as the release `compose.yaml` mounts it): the new token gets 200 on `/v1/meta` after `SIGHUP`; a removed token and its cookie get 401; a cookie of `reader` stays at 401 after `token remove reader` and `token new reader`
- [ ] `token::secret_never_logged`: with a marker as the secret, no log line and no `--json` of `token list` holds it
