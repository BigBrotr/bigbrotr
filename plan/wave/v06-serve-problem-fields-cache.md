Title: Over HTTP each problem type has its status and its wait, and the cache headers follow the caller
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve
Depends on: #785, #797, v04-core-problem-wait-fits

**Goal.** A client learns from a refusal how long to wait, and a browser or a proxy keeps an answer only for the reader it was made for.

**Context.** `docs/spec/api.md#errors` (the rows `rate-limited` with `quota`, `search-building`, `rank-unavailable`, `not-found` with `what` `ranking` and `route`; "The wait is in the body"), `#conventions` ("Headers": a weak `etag` of the body that the caller gets, `private, no-cache`, `public, max-age=60`, `no-store`, `HEAD`, compression, the RateLimit headers), `#res-rank`, `#search`. The body fields come from #v04-core-problem-wait-fits. Today a problem has no cache rule, so a proxy could give the `429` of one address to everyone.

**Design.** `rate-limited` gains `quota` (`token`, `address`, `global`, `busy`) and `retry_after_s` equal to the `Retry-After` header. `search-building` (503, `progress`) is the answer of a search while the index is built; `rank-unavailable` (503, `state`) of a ranking with seeds and no converged run; no seeds is `404 not-found` with `what` `ranking`; an unknown path is `not-found` with `what` `route`. The header layer writes `cache-control` by the caller and the route: `private, no-cache` to a token; `public, max-age=60` to an anonymous `200`; `no-store` on every problem and every `ops` route. The `etag` is weak, computed from the body of the caller without `as_of_ms`, and for a statistic without `complete_to` and `rebuilding`. `HEAD` answers on every `GET` route; bodies are compressed with `zstd` or `gzip` by `accept-encoding`; the RateLimit headers go on token answers and on every `429`, not on an anonymous `200`. Ordinary cases: a `HEAD` of a route with a problem; a body under 1 KiB (not compressed). Out of scope: `vary` and other origins (#v06-serve-other-origins).

**Acceptance**
- [ ] `problem::one_status_per_type_http`: every type of `api.md#errors` has its one status over HTTP; a `429` names its `quota` and has `retry_after_s` equal to its header; a third `rank?from=` of one caller is `busy`
- [ ] `http::cache_rules`: a token answer has `private, no-cache` and a `304` on a repeat with its `etag`; an anonymous `200` has `public, max-age=60` and no RateLimit header; a `429`, a `401`, a `503` and `/v1/status` have `no-store`; no answer to a token has `public`
- [ ] `http::etag_of_the_callers_body`: one `etag` across a change of `as_of_ms` and of `complete_to`; another for a token and for an anonymous reader when their bodies differ
- [ ] `http::head_and_compression`: `HEAD` of every `GET` route answers its headers and no body; a body of 100 KiB with `accept-encoding: zstd` comes compressed and equal after decoding
