Title: bigbrotr meta, relay list --count-by and relay show --nip11 print the documents of the API, and the states of the ranking are tokens
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve, store, app
Depends on: #788

**Goal.** Every document of a public resource but three has a command, and no program reads a sentence to learn a state.

**Context.** `docs/spec/api.md#documents` ("Every document of a public resource has a CLI twin, but for three"), `#names` (the row of `rank_state`), `#res-meta`, `#res-relays`, `#res-relay`, `docs/spec/cli.md#command-tree`. The builders `Query::meta`, `Query::relay_counts` and `Query::nip11` exist with the routes (#788, #2324). On `dev` the values of `rank_state`, `surfaces.rank` and `surfaces.nip85` are sentences (`"no seeds"`) in `crates/core/src/doc/`, and `docs/spec/api.md#res-author` and `#res-meta` list their words for a test of `crates/core/tests/doc.rs`.

**Design.** Each of the three commands calls its builder and prints the document with `--json`, or its text from the document alone: `bigbrotr meta`; `relay list --count-by state|health|network|country` with the filters of the list; `relay show <relay> --nip11` with the versions, newest first. The states become tokens: `ready`, `no_seeds`, `no_converged_run`, `over_memory_bound`, `not_in_graph`; `off`, `served`, `pushed`, `served_and_pushed`; with the word lists of `api.md`, the test that reads them and the golden files, and the row leaves `api.md#names`. Ordinary cases: a relay with no NIP-11 document (a page with no item); a relay that is not in the registry (`not-found`). Out of scope: `/v1/config`, which has no command; the fields of meta (#801).

**Acceptance**
- [ ] `doc::rank_states_are_tokens`: the golden author and the meta document hold the tokens, the word lists of `api.md#res-author` and `#res-meta` equal the enums, and a document with `"no seeds"` fails its schema
- [ ] `meta::command_equals_route` (real engines): `bigbrotr meta --json` equals `/v1/meta` for a token, and its text is the rendering of that document
- [ ] `read::relay_counts_and_nip11` (real engines): `relay list --count-by health` and `relay show <relay> --nip11` equal their routes on a fixture with a relay with two versions and one with none; an unknown relay exits 4
