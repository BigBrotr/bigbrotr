Title: An engine that does not answer is tried three times and named with its address, and a refusal of the engine is store-refused
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, app
Depends on: #1980

**Goal.** The commonest error of all says where it looked and why it failed, and a statement that the engine refused is never reported as "does not answer".

**Context.** `docs/spec/cli.md#errors` (both examples and their tests), `#output` ("An engine that does not answer…"), `docs/spec/api.md#errors` (`store-unavailable`). Seen with closed ports on 2026-12-22: `error: ClickHouse does not answer` / `clickhouse: connect: network error: client error (Connect)` / `docker compose ps clickhouse`, after 0.0 s. Seen on staging: `doctor` prints the same title and the same hint for `Code: 241 … MEMORY_LIMIT_EXCEEDED`, a statement that ClickHouse refused. #1980 makes `store::Error` build its own problem document.

**Design.** A connection error of ClickHouse or PostgreSQL is tried 3 times in 6 s (start values, injected sleep) before it is a problem. The problem `store-unavailable` holds the engine, its address without user and password, the cause in words (`connection refused`, `name not found`, `timed out`) and three ways forward, each a whole command with what it shows; for ClickHouse it says whether PostgreSQL answers. An error that the engine returns for a statement (a memory or time limit, a missing grant, a full disk) is the problem `store-refused`, status 503 for a limit and 500 for a grant, with the code and the text of the engine as inert text, exit 1, and no hint to look at the container. Out of scope: the stored invariants that let `doctor` run in seconds (v0.3, its own issue).

**Acceptance**
- [ ] `errors::engine_down_names_address_and_cause`: with a closed port, `event`, `doctor` and `status` print the address without its password, `connection refused`, `3 tries in 6 s` of the injected clock and the three ways forward of `docs/spec/cli.md#errors`; `--json` prints `store-unavailable` with the same `fix`
- [ ] `errors::engine_refusal_is_store_refused` (real ClickHouse): a statement over a memory limit of 1 MiB gives `store-refused` with code 241, exit 1, and no `docker compose ps` line
- [ ] `errors::retry_carries_a_short_restart`: an engine that answers at the second try gives the answer of the command and no error
- [ ] `errors::no_password_in_any_text`: with a marker as the password of both URLs, no text and no document of a failed command holds it
