Title: The documentation of each tag has a page of API changes, generated from the schemas and the OpenAPI document of two tags
Type: Feature
Milestone: v0.7
Lane: serve
Locks: docs
Depends on: #789

**Goal.** A developer of a client reads what changed in the documents and the routes of a release without a comparison of two specifications by hand.

**Context.** `docs/spec/api.md#versioning` ("What changed"). The committed schemas change only by additions from the settle, and the gate already fails on a removed or retyped key (`docs/spec/api.md#documents`); `openapi.json` is published per tag by the site workflow (`docs/spec/code.md#ci`). Today a change of `/v1` is a line of the release notes that a person writes.

**Design.** `docs/guide/build` gains one step: it takes `openapi.json` and the schemas of the tag and of the tag before (the published files of the site, or the two binaries with `bigbrotr schema openapi`), and writes the page "API changes" of that tag: the routes, parameters, keys and values of open lists that were added; before the freeze also those that changed or left, each marked. The difference is a pure function of two JSON documents, in `crates/serve` beside the generator of `openapi.json`, with a table test. With no tag before, the page lists nothing and says so. Ordinary cases: a new optional parameter; a new value of an open list; a new route; a key that moved from optional to required (a change, before the freeze). Out of scope: the release notes of the operator.

**Acceptance**
- [ ] `openapi::diff_table`: for pairs of small documents (a key added, a parameter added, a route added, a value added to an open list, a key retyped), the function gives the expected lines and no other
- [ ] `docs::api_changes_page`: `docs/guide/build` with two binaries that differ by one added key writes a page "API changes" that names that key, its document and its description, and nothing else
- [ ] `docs::api_changes_first_tag`: with one binary only, the page says that no earlier tag exists, and the build exits 0
