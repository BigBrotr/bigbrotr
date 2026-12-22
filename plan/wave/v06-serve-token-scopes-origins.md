Title: A token has the scope read or ops, and public mode answers other origins for anonymous reads only
Type: Feature
Labels: critical
Milestone: v0.6
Lane: serve, app
Depends on: #791, #786

**Goal.** An operator gives a researcher or a service a token that does not open the status and the configuration, and a web client of another origin reads a public installation as any anonymous reader does.

**Context.** `docs/spec/api.md#access` ("A token has a scope", "Other origins"), `docs/spec/security.md#public-mode` (the same two rules with what a page of another origin can and cannot do), `docs/spec/api.md#errors` (`token-scope`). Today every token opens the operator view, and cross-origin requests are refused unless `[serve] allowed_origins` names the origin, so a public API is closed to web clients.

**Design.** The tokens file has a fourth field, `read` or `ops`; a line with three fields is refused at start with the line number (no stage keeps a file). The access layer turns a request into `Token(name, scope)` or `Anonymous`; the route table marks each route `public`, `read` or `ops`; a `read` token on an `ops` route gets `403 token-scope` with `needs`. `init` writes `ops`; `bigbrotr token new <name>` writes `read` unless `--ops`; a new secret is `bbt_` and 48 hex characters. In `public` mode an anonymous `GET` or `HEAD` of a public route gets `access-control-allow-origin: *` and no `access-control-allow-credentials`; a request with a token or a cookie, any request in `private` mode and every `ops` route get a CORS header only for an origin of `allowed_origins`. Ordinary cases: a preflight `OPTIONS`; a request with an `Origin` and a cookie; a `read` token in the login link (the session has its scope). Out of scope: quotas (#797).

**Acceptance**
- [ ] `access::read_token_is_not_ops`: a `read` token gets `200` on every public resource and on `/v1/rank`, and `403 token-scope` with `needs` `ops` on `/v1/status`, `/v1/config` and their pages; an `ops` token gets `200` on all
- [ ] `access::public_cors_is_anonymous_only`: in `public` mode an anonymous `GET` of `/v1/events` with an `Origin` header gets `*` and no credentials header; the same with a token or a cookie, any request to `/v1/status`, and any request in `private` mode get no CORS header unless the origin is listed
- [ ] `token::new_writes_scope_and_prefix`: `token new a` writes a line with a `bbt_` secret and `read`, `token new b --ops` with `ops`; `token list --json` prints name, quota and scope and no secret
- [ ] `serve` refuses a tokens file with a line of three fields or an unknown scope, with exit 2 and the line number
