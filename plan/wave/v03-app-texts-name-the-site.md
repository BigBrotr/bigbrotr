Title: Every message of the binary names a page of the documentation site by its URL, never a file of the repository
Type: Task
Labels: critical
Milestone: v0.3
Lane: app, collect, store, store-ops, census

**Goal.** No text that an operator reads points to `docs/spec/…` or `deploy.md#…`: it gives a whole command, or the URL of a page of the documentation site of this version.

**Context.** `docs/spec/cli.md#rules` ("A text for people names a page of the documentation site by its full URL with the version"), `#output` (a way forward is a whole command). Seen in the binary of 2026-12-22: `set BIGBROTR_POSTGRES_URL (docs/spec/deploy.md#compose)` (`crates/bigbrotr/src/main.rs`), `setup … (BIGBROTR_BACKUP_URL: deploy.md#backup; secret files notify_url, heartbeat_url: deploy.md#monitoring)` (`config::setup_gaps`), `set BIGBROTR_BACKUP_URL in .env, then bigbrotr config env (docs/spec/deploy.md#backup)` (`crates/store/src/ops/backup`); two texts of `crates/bigbrotr/src/collect/mod.rs` name a file too. The header of the generated `SCHEMA.md` (`crates/store/src/migrations/schema.rs`) is no message and keeps its path. The site address has one source, the macro `site!` of `main.rs`, which #2227 moves; the alert rules already print `https://bigbrotr.com/docs/<version>/alerts#<kebab-name>`.

**Design.** One function gives `https://bigbrotr.com/docs/<major.minor>/<page>#<anchor>` from a page and an anchor of a closed list (`setup`, `backup`, `restore`, `requirements`, `disk`, `alerts`, `problems`); a crate below `app` takes the base as a value, never its own constant. Each message that named a repository file takes the page, and a message with no engine address says `this command needs a running installation; in the install folder: ./bigbrotr status`. A fix that was a part of a command becomes the whole command. Out of scope: the help texts (#v03-app-help-groups-examples), the pages themselves (#v03-docs-operator-pages).

**Acceptance**
- [ ] `texts::no_repository_path`: no string literal of a message, a fix or a hint under `crates/*/src` holds `docs/spec` or `.md#`; comments are not read. The two strings of `render/event.rs` and `render/relay.rs` belong to #v03-app-read-texts, which changes them with their examples
- [ ] `texts::docs_urls_of_the_closed_list`: every documentation URL that the binary can print is a page and an anchor of the list, with the version of the binary
- [ ] `status::no_engine_address_text`: `status` with no engine address exits 2 with `this command needs a running installation` and the `./bigbrotr status` line
- [ ] `check::setup_line_names_the_page`: `config check` prints `setup` with `how: https://bigbrotr.com/docs/<version>/setup` and no file name of the repository
