Title: Public mode answers other origins for anonymous reads only, and no cache gives an answer to the wrong reader
Type: Feature
Labels: critical
Milestone: v0.6
Lane: serve
Depends on: #791, #785

**Goal.** A web client of another origin reads a public installation as any anonymous reader does, and never an answer that was made for a token.

**Context.** `docs/spec/api.md#access` ("Other origins": the preflight, the exposed headers, the threat of an installation that only the visitor's network reaches), `#conventions` (the row "Headers": `vary`, `no-store` on a problem and on an operator resource), `docs/spec/security.md#public-mode`, `docs/spec/config.md#serve` (`allowed_origins`). #791, by its new body, builds the scopes and marks each route `public`, `read` or `ops`. Without this issue cross-origin requests are refused unless `[serve] allowed_origins` names the origin, so a public API is closed to web clients.

**Design.** In `public` mode an anonymous `GET` or `HEAD` of a public route, and an anonymous `POST /v1/events/query`, gets `access-control-allow-origin: *`, no `access-control-allow-credentials`, and `access-control-expose-headers` with the six headers of `api.md#access`, on a `200` and on a problem. Its preflight gets `204` with the methods, `content-type` and `access-control-max-age: 600`, and never allows `authorization`. A request with a token or a cookie, any request in `private` mode and every `ops` route get CORS headers only for an origin of `allowed_origins`. Every answer has `vary: authorization, cookie, accept-encoding, origin`. Ordinary cases: a request with an `Origin` and a cookie; a preflight that asks for `authorization` from an origin that is not listed; a `429` across origins. Out of scope: quotas (#797); the cache times (#v06-serve-problem-fields-cache).

**Acceptance**
- [ ] `access::public_cors_is_anonymous_only`: in `public` mode an anonymous `GET` of `/v1/events` with an `Origin` header gets `*`, the exposed headers and no credentials header; the same with a token or a cookie, any request to `/v1/status`, and any request in `private` mode get no CORS header unless the origin is listed
- [ ] `access::preflight_never_allows_authorization`: an `OPTIONS` for an anonymous read gets `204` with `*` and no `authorization` in the allowed headers; from a listed origin for a token read it names that origin and allows it
- [ ] `http::vary_on_every_answer`: every route answers with the four names in `vary`, and a `429` of a public route has `*` and `no-store`
