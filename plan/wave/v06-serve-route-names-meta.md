Title: A URL says what it returns: /v1/events/count and -/nip11, the states of the ranking as tokens, and a command for meta, the relay counts and the NIP-11 versions
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve, store, app
Depends on: #787, #788, #800, #801

**Goal.** No route and no document of the HTTP surface is built under a name that the vocabulary refuses, and every document of a public resource but three has a command.

**Context.** `docs/spec/api.md#resources` (`GET /v1/events/count`; `…/-/nip11`, `bigbrotr.nip11/1`, `bigbrotr.nip11_doc/1`), `#documents` ("Every document of a public resource has a CLI twin, but for three"), `#names` (the rows of these names). On `dev`: the count of events is `/v1/count` in the example of `api.md#counts`, beside `/v1/relays/counts`; `links.docs` of the relay document is written in `crates/store/src/lookup/relay.rs`, with the golden file `crates/core/tests/golden/relay-1.json` and the example of `docs/spec/census.md#reading`; `rank_state`, `surfaces.rank` and `surfaces.nip85` are sentences (`"no seeds"`) in `crates/core/src/doc/`, and `docs/spec/api.md#res-author` and `#res-meta` list their words for a test of `crates/core/tests/doc.rs`. #787 and #788 build the routes by their new bodies, and #801 the meta document.

**Design.** The renames of what `dev` has: `links.docs` becomes `links.nip11`, in the lookup, the golden file and the two examples; the example of `api.md#counts` takes the new route; the states become tokens (`ready`, `no_seeds`, `no_converged_run`, `over_memory_bound`, `not_in_graph`; `off`, `served`, `pushed`, `served_and_pushed`), with the word lists of `api.md` and the test that reads them, and the rows leave `api.md#names`. One NIP-11 version is `bigbrotr.nip11_doc/1`, with `format` first. The commands `bigbrotr meta`, `relay list --count-by <field>` and `relay show <relay> --nip11` print their documents; the pair list of `cli_equals_http` gains them. Ordinary cases: a relay with no NIP-11 document (a page with no item); a version whose body is no JSON (`raw`). Out of scope: `/v1/config`; the fields of meta (#801).

**Acceptance**
- [ ] `http::routes_have_vocabulary_names`: `/v1/events/count` and `…/-/nip11` answer with their documents; `/v1/count` and `…/-/docs` are `404 not-found` with `what` `route`; one NIP-11 version starts with `"format": "bigbrotr.nip11_doc/1"`
- [ ] `doc::rank_states_are_tokens`: the golden author and the meta document hold the tokens, the word lists of `api.md#res-author` and `#res-meta` equal the enums, and a document with `"no seeds"` fails its schema
- [ ] `lookup::relay_links_nip11` (real engines): `relay show <url> --json` has `links.nip11` and no `links.docs`, and the path answers with `bigbrotr.nip11/1`
- [ ] `conformance::cli_equals_http` passes for `meta`, `relay_counts` and `nip11`, and its pair list has every document of a public resource but `index`, `resolve` and `nip11_doc`
