Title: GET /v1 lists the routes, GET /v1/stats and GET /v1/resolve answer over HTTP, and every document links itself
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve, store, app
Depends on: #787, #788, #789, #791, #797, #701, v04-core-statistics-index

**Goal.** A program or an agent that knows only the address of an installation finds every route, every statistic with its meaning, and the document of any identifier, with no prose.

**Context.** `docs/spec/api.md#res-index` (`bigbrotr.index/1`, `bigbrotr.resolve/1`), `#res-stats-index`, `#documents` (`links.self`, `links.methods`; the three documents with no command), `#res-relays` (`url=`), `#resources` (`/docs/methods`). Today `/v1` has no document, and the resolver of the universal box has no route for a program. The router table and `openapi.json`: #789; the caller and its limits: #791, #797; `Query::resolve`: #701. `links` are written in `crates/store/src/lookup/` (lane store).

**Design.** `GET /v1` is printed from the router table that `openapi.json` reads, with the access of each route (`public`, `read`, `ops`) and the `limits` of the caller. `GET /v1/stats` and `GET /v1/stats/summary` serve the documents of the core. `GET /v1/resolve` calls `Query::resolve` with the caller, so it answers as the resource of its type does. Every document type gains `links.self`, written by the function that writes relay paths: `null` for a filter that came in a body and for a relay whose path the caller may not see; a statistics document also `links.methods`. `GET /v1/relays?url=` returns the one relay. `/docs/methods` serves the page "How it is counted", printed from the list of the statistics index. Ordinary cases: a 64-hex input that is an event and an author (`also`); an `nsec1` input (refused, never logged). Out of scope: the page of the statistics index (the web plan).

**Acceptance**
- [ ] `index_lists_every_route`: every route of the router under `/v1` is in `routes` with the document of its answer and its access, and none else; an anonymous request in `public` mode gets the anonymous limits, a token its own
- [ ] `http::stats_index_equals_cli`: `GET /v1/stats` and `GET /v1/stats/summary` equal `bigbrotr stats --json` and `stats summary --json`; each `links.methods` answers `200` with the block of its question
- [ ] `resolve::over_http`: each row of the resolver table gives its `type` and a `links.self` that answers `200`; `nsec1…` is `400` and absent from every log line
- [ ] `links::self_repeats`: for one document of each type that a `GET` returns, a `GET` of its `links.self` gives the same document; a statistics answer with `as_of` keeps `as_of` in its link; the document of `POST /v1/events/query` has `links.self` `null`
- [ ] `relays::by_url`: `url=` gives one item with its `links.self` for a relay with a path, an IPv6 literal and a path segment `-`
