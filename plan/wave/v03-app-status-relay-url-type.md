Title: status relay refuses a relay URL that breaks the URL rules with the problem type relay-url, as the relay commands do
Type: Bug
Labels: correctness
Milestone: v0.3
Lane: app

**Goal.** One fault, one problem type: a relay URL that breaks the URL rules gives `relay-url` and exit 2 on every command that takes one.

**Context.** `crates/bigbrotr/src/status/mod.rs:533-546` builds its own failure with the type `invalid-url`. `relay probe` (`crates/bigbrotr/src/probe.rs:116`) and the `relay` commands (`crates/bigbrotr/src/relay/mod.rs:163,349,414`) call `cli::relay_url` (`crates/bigbrotr/src/cli/fail.rs:123`), type `relay-url`. `docs/spec/api.md#errors` lists one type for this fault, `relay-url`, and no `invalid-url`. `crates/bigbrotr/tests/status.rs:347` asserts the old type and changes with the code. Found by the plan of 2026-12-21 (List L); it was a box on #2168, which holds 16 boxes.

**Design.** `status relay` calls `cli::relay_url`, so one function gives the failure of a bad relay URL: type, title, a detail that names the rule and never the input, the fix. The order of the checks of `status` stays: the PostgreSQL address first, then the URL. Hostile, race and restricted cases: an input with control or bidirectional characters, or of 10,000 bytes (the output names the rule and never holds the input); no race, because nothing is read before the check; with no PostgreSQL address the address failure comes first, as now.

**Acceptance**
- [ ] `status::relay_url_type`: `status relay https://x\u{202e}.org` and `status relay ws://abc.onion` exit 2 with the type `/docs/problems#relay-url`, in text and with `--json`
- [ ] `status::relay_url_same_as_relay_commands`: for a bad scheme, an onion of the wrong length and a 10,000-byte input, `status relay`, `relay probe` and `relay show` give the same type, title and exit code, and no output holds the input
- [ ] `status::relay_url_valid_unchanged`: a URL in the registry still exits 0 with `status relay --json`, and a valid URL that the registry does not have keeps its type and exit code of `dev` (read by the test before the change and written in it)
