Title: A relay is named by its URL, its bare host or its number in every command that looks one up, and the answer prints both
Type: Feature
Milestone: v0.3
Lane: app

**Goal.** `bigbrotr relay show nos.lol` and `bigbrotr relay show 17` answer as `bigbrotr relay show wss://nos.lol` does, and a relay number from a log line leads to its relay.

**Context.** `docs/spec/cli.md#grammar` (a relay reference), `#relay` (the header line carries the relay number). Seen on 2026-12-22: `bigbrotr status relay nos.lol` exits 2 with `scheme not allowed: only ws and wss`; logs and notifications name a relay by its number only, by the rule of `docs/spec/security.md#logs`, and no command takes or prints that number. The parser of today is `cli::relay_url` (`crates/bigbrotr/src/cli/fail.rs`); #2211 gives `status relay` the problem type `relay-url`.

**Design.** One function `cli::relay_reference` reads the argument of `relay show`, `relay block`, `relay unblock`, `relay check`, `relay sync` and `status relay`: digits only are a relay number, looked up in the registry; a text with no scheme is read as `wss://` and then goes through the URL rules; a URL goes through them as today. A number that is no relay exits 4. The first line of each answer prints the canonical URL and `relay <number>`, and the documents carry the number (`bigbrotr.relay/1` has it as `relay_id`). `relay add` and `relay normalize` keep the strict form: they judge a URL. The same pull request changes the header line of the examples of `cli.md#relay` with the render test that reads them. Out of scope: `--relay` of the v0.4 commands (their issues read the same function).

**Acceptance**
- [ ] `relay::reference_forms` (real engines): `wss://nos.lol`, `nos.lol`, `NOS.lol/` and the number of that relay give the same document from `relay show --json`
- [ ] `relay::unknown_number_is_not_found`: `relay show 999999` exits 4; `relay show http://x.example` exits 2 with the problem `relay-url`
- [ ] `relay::header_names_url_and_number`: the first line of `relay show`, `status relay` and the question of `relay block` hold the canonical URL and `relay <number>`
- [ ] `relay add nos.lol` exits 3 with the row `rejected: scheme must be ws or wss (R1)`, as today
