Title: init prints the sessions of cli.md in 80 columns, a next block that works as pasted, and says what to do in a folder that is not empty
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #615, #564

**Goal.** What a person reads and pastes during `bigbrotr init` is the text of `docs/spec/cli.md#init`, and each command of it works in the install folder.

**Context.** `docs/spec/cli.md#init` (the three sessions, the paragraph on the `next:` block, the help examples, the tests), `#grammar` ("One command form": the `next:` block and the `README` print the literal `./bigbrotr`), `docs/spec/deploy.md#compose` (the Docker check is the first line of the install, because `init` cannot see the Docker version). #615 builds the plan, the questions and the files. The session of the plan before ended with `next: bigbrotr config check`, which is no command in the install folder, and had lines of up to 104 columns.

**Design.** The session text comes from one renderer over the plan of #615, tested against the three examples with the machine facts and the clock fixed. The summary has the lines of the spec, with `setup` and the page of the setup gaps; with `--backup` it prints `backup` with the target kind, and for `s3://` the line about `secrets/backup_credentials`. The `next:` block is `docker compose up -d` and `./bigbrotr status`; then the line `after an edit of bigbrotr.toml` and the link line. A folder that is not empty: exit 2, the files found, how to start again. `--relays <url>` exits 2 and names `--relay`. `init --help` has the five examples of the spec. The `README` prints its commands as `./bigbrotr …`. Out of scope: the files (#615), the host probe line (#1979).

**Acceptance**
- [ ] `init::session_text`: the default session, the session that does not fit and the session below the smallest memory equal the examples of `docs/spec/cli.md#init` line by line, and no line is longer than 80 columns
- [ ] `init::next_block_works_as_pasted` (the release Compose): after `init --yes`, the two commands of the `next:` block run as printed in the install folder and `./bigbrotr status` exits 0
- [ ] `init::existing_files_named`: in a folder with `bigbrotr.toml` and `.env`, exit 2 with both names and the line that says how to start again
- [ ] `init::relays_flag_names_relay`: `init --relays wss://x` exits 2 with `for a URL write --relay wss://x`
- [ ] `help::examples_parse` holds for the five examples of `init --help`
