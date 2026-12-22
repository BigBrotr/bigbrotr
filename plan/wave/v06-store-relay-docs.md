Title: The store builds bigbrotr.docs/1, the NIP-11 versions of a relay, and one stored version, so -/docs has a document to serve
Type: Feature
Labels: critical
Milestone: v0.6
Lane: store, core
Depends on: v05-census-nip11-facts, #742

**Goal.** `Query` builds `bigbrotr.docs/1`, the page of the NIP-11 versions of one relay, and the object of one version, so #788 serves `…/-/docs` and `…/-/docs/{sha256}` with them.

**Context.** `docs/spec/api.md#documents` (`bigbrotr.docs/1`: a page, no CLI command, v0.6), `docs/spec/api.md#res-relay` ("`…/-/docs` lists the NIP-11 versions (sha256, first and last time fetched). `…/-/docs/{sha256}` returns `{"sha256", "fetched_ms", "document"}`, or `"raw"` when the stored body is not valid JSON"), `docs/spec/api.md#pagination`, `docs/spec/census.md#check-result` (`doc` of a `nip11` row; `docs` by sha256). #788 serves both routes "with the document that `Query` builds" and names #746, which builds neither; #800 leaves them out (found by the review of plan PR #2228). Tables: `docs` (#728), the `nip11` rows (#732).

**Design.** A type in `crates/core/src/doc/` for the page and one for the version, with the field names of `api.md`. The page reads the relay's census `nip11` rows by the key `(type, host, relay)`: one item per distinct `doc`, with the first and the last `at` that named it, newest last first, with the cursor of `api.md#pagination`. The version reads the `docs` row (`FINAL`) of a sha256 that a `nip11` row of this relay names, with `fetched_ms` the last such `at`; the body parsed as JSON, else `raw`. Hostile, race and restricted cases: a sha256 that this relay never named gives `not-found`, also when another relay stored it; a body of 1 MiB nested 10,000 deep gives `raw`, never a stack overflow; a row whose `docs` row is not stored yet is not listed. Out of scope: the routes (#788), the relay page (#810).

**Acceptance**
- [ ] `lookup::relay_docs` (real engines): a relay whose `nip11` rows name 3 versions, one of them twice with another between: each item equals the test's own SQL (first and last `at` per `doc`), newest first; a page of 2 and its cursor give the third; a relay with no document gives an empty page
- [ ] `lookup::relay_doc_version`: a JSON body gives `document` equal to its parsed body; a body that is not JSON, and one nested 10,000 deep, give `raw`; a sha256 of another relay's document gives `not-found`
- [ ] The two types serialize to the field names and the example forms of `docs/spec/api.md#res-relay`, checked by a test that reads the example back
