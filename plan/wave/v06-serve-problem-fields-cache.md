Title: A problem carries its wait and what would fit, and the cache rules follow what can change
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve
Depends on: #785, #797

**Goal.** A script that gets a refusal knows how long to wait or what narrower read would pass, from the document alone, and a browser or a proxy keeps an answer as long as it cannot change.

**Context.** `docs/spec/api.md#errors` ("The wait is in the body", "The budget refusal says what would fit"; the fields `retry_after_s`, `fits`, `quota`), `#conventions` (the row "Headers": `private, no-cache`, `max-age=86400` for a pinned cut, the volatile keys of the ETag, `HEAD`, compression, the RateLimit headers on anonymous answers). Today the wait is only in the `Retry-After` header, which the CLI does not have; the budget refusal names no window that fits; token answers have `no-store` beside an `etag`; `HEAD` and compression are not specified.

**Design.** `ProblemDoc` gains `retry_after_s` (for `rate-limited`, `index-incomplete`, `busy`), `quota` (`token`, `address`, `global`) and `fits`. The core computes `fits.since` by one more `EXPLAIN ESTIMATE` on a window cut in proportion to the budget, and gives `null` when that window is still over it; the `fix` of `query-too-broad` names the export command of the same filter. The header layer writes `cache-control` by the caller and by the route (`private, no-cache`; `public, max-age=60`; `public, max-age=86400` for a statistics answer with `as_of` on a table kept per insert day), leaves `complete_to` and `rebuilding` out of the ETag of a statistic, answers `HEAD` on every `GET` route, compresses with `zstd` or `gzip` by `accept-encoding`, and writes the RateLimit headers on every counted answer. Ordinary cases: a `HEAD` of a route with a problem; a body under 1 KiB (not compressed); no `accept-encoding`.

**Acceptance**
- [ ] `problem::wait_is_in_the_body`: a `429` and both `503` types carry `retry_after_s` equal to the `Retry-After` header, over HTTP and from the CLI with `--json`; a `429` names its `quota`
- [ ] `problem::fits_passes` (real engines): for a filter over the budget by time, the request with `since` = `fits.since` answers `200`; for a filter that no window makes fit, `fits` is `null`
- [ ] `http::cache_rules`: a token answer has `private, no-cache` and a `304` on a repeat with its `etag`; a statistics answer with `as_of` has `max-age=86400` and one `etag` across a change of `complete_to`
- [ ] `http::head_and_compression`: `HEAD` of every `GET` route answers its headers and no body; a body of 100 KiB with `accept-encoding: zstd` comes compressed and equal after decoding
- [ ] An anonymous answer in `public` mode carries `ratelimit` and `ratelimit-policy`
