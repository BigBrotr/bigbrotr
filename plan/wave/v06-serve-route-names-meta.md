Title: The count of events is /v1/events/count, the NIP-11 versions are -/nip11, and meta says the access mode, the configuration periods and the span of the record
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve, app
Depends on: #788, #801, #787

**Goal.** A URL says what it returns, and a reader with no token learns from `/v1/meta` which configuration held when, so the `config_hash` of a cited number resolves.

**Context.** `docs/spec/api.md#resources` (`GET /v1/events/count`; `…/-/nip11`, `bigbrotr.nip11/1`, `bigbrotr.nip11_doc/1`; "Every document has a CLI twin"), `#res-meta` ("What meta gains"), `#names` (the rows of these names and of the tokens of `rank_state` and `surfaces`). Today the count of events is `/v1/count` beside `/v1/relays/counts`; the NIP-11 versions are `-/docs` and `bigbrotr.docs/1`, the word of the documentation; one version has no `format`; meta has `access` (the word of a session), the levels of now only, no span of the record and no limits; `relay_counts`, `meta` and the NIP-11 versions have no command, so `cli_equals_http` leaves them out (#800).

**Design.** The routes and document names of `api.md#resources`. `bigbrotr.meta/1`: `access_mode`; `collect` (the periods of `config_log`: `from_ms`, `to_ms`, `config_hash`, `provenance`, `since`, `networks`, `levels`) in place of `provenance` and `levels`; `source`; `record` (`first_insert_day`, `complete_to`, the first and last month that an `ok` session covers); `limits`; `anonymous`. The states of `surfaces` and `rank_state` are tokens. The commands `bigbrotr meta`, `relay list --count-by <word>` and `relay show <relay> --nip11` print the three documents; the pair list of `cli_equals_http` gains them. The example of `api.md#counts` changes to the new route with the code. Ordinary cases: an installation with imports only (`collect` empty); a relay with no NIP-11 document (a page with no item); a version whose body is no JSON (`raw`). Out of scope: `/v1/config`.

**Acceptance**
- [ ] `http::routes_have_vocabulary_names`: `/v1/events/count` and `…/-/nip11` answer with their documents; `/v1/count` and `…/-/docs` are `404 not-found` with `what` `question`; one NIP-11 version starts with `"format": "bigbrotr.nip11_doc/1"`
- [ ] `meta::config_hash_resolves`: after two starts of collect with two files, `collect` has two periods, and the `config_hash` in the cut of a statistics answer equals that of the period that holds its `as_of`
- [ ] `meta::record_and_limits`: `record` equals the test's own SQL over `sessions` and `derived_state`; an anonymous request gets the anonymous `limits`
- [ ] `conformance::cli_equals_http` passes for `meta`, `relay_counts` and `nip11`, and its pair list has no document of a public resource without a command
