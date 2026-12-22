Title: A refused request names its quota, and the cache headers and the compression of an answer follow its reader
Type: Feature
Labels: critical
Milestone: v0.6
Lane: serve
Locks: deps
Depends on: #797

**Goal.** A client learns from a refusal which quota it used and how long to wait, and a browser or a proxy keeps an answer only for the reader it was made for.

**Context.** `docs/spec/api.md#errors` (the row `rate-limited` with `quota`), `#conventions` ("Headers": the `etag` of the body that the caller gets, `private, no-cache`, `public, max-age=60`, `no-store`, compression, the RateLimit headers). The fields `quota` and `retry_after_s` of the document: #v04-core-problem-wait-fits. The front of `serve` (#785) writes `no-store` on every answer, a weak `etag` without `as_of_ms`, `304`, `HEAD` and `vary`. `zstd` is in the workspace, not yet in `crates/serve`.

**Design.** Each refusal of #797 fills `quota` (`token`, `address`, `global`). The front writes `cache-control` by the caller and the route: `private, no-cache` on the `200` of a token or a cookie; `public, max-age=60` on an anonymous `200`; `no-store` stays on every problem and on every `ops` route. The `etag` leaves out `complete_to` and `rebuilding` of a statistic too: a repeated read is new only when a number is. A body of 1 KiB or more is compressed with `zstd` when `accept-encoding` takes it, the one encoding beside none. Ordinary cases: `accept-encoding` with `zstd;q=0`; a `HEAD` of a compressed answer; a `304` with no body. Out of scope: other origins (#v06-serve-other-origins); `search-building` (#867), `rank-unavailable` (#891) and the quota `busy` (#893), which come with their routes.

**Acceptance**
- [ ] `problem::quota_is_named`: the `429` of a token over its quota, of an address over its own and of all addresses over the cap have `quota` `token`, `address` and `global`, each with `retry_after_s` equal to its `Retry-After` header and with `no-store`
- [ ] `http::cache_rules`: a token answer has `private, no-cache` and a `304` on a repeat with its `etag`, for a statistic with `as_of` also after `complete_to` moved; an anonymous `200` has `public, max-age=60` and no RateLimit header; `/v1/status` has `no-store`; no answer to a token has `public`
- [ ] `http::compression`: a body of 100 KiB comes as `zstd` for a client that takes it and equal after decoding, and plain for one that names only `gzip`; a body under 1 KiB comes plain
