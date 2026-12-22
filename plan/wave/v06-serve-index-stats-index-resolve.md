Title: GET /v1 lists the routes, GET /v1/stats lists the statistics, GET /v1/resolve names an identifier, and every document links itself
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve, app
Depends on: #787, #788, #700

**Goal.** A program or an agent that knows only the address of an installation finds every route, every statistic with its meaning, and the document of any identifier, with no prose.

**Context.** `docs/spec/api.md#res-index` (`bigbrotr.index/1`, `bigbrotr.resolve/1`), `#res-stats-index` (`bigbrotr.stats/1`), `#documents` (`links.self`, `links.methods`), `#res-relays` (`url=`). Today `/v1` has no document, the statistics have no list, and the resolver of the universal box has no route for a program.

**Design.** One list in `core` declares each statistics question once: `question`, `theme`, `meaning`, `axis`, `periods`, `params` with defaults, `denominator`, `as_of` kind, `views`, and the read of its headline value `now`. `Query::stats_index` fills `available`, `complete_to`, `now` and the `missing` words from the same sources as the documents; `bigbrotr stats` with no question prints it. `GET /v1` is printed from the router table that `openapi.json` reads, with the limits of the caller. `GET /v1/resolve` calls `Query::resolve` (#701). Every document type gains `links.self`, written by the function that writes relay paths; a statistics document also `links.methods`. `GET /v1/relays?url=` returns the one relay. Ordinary cases: a 64-hex input that is an event and an author (`also`); an `nsec1` input (refused, never logged); a question that the installation cannot answer (`available` false with its word); an anonymous caller and a token (their own `limits`). Out of scope: the page of the statistics index (the web plan).

**Acceptance**
- [ ] `index_lists_every_route`: every route of the router under `/v1` is in `routes` with the document of its answer and its access, and none else; an anonymous request in `public` mode gets the anonymous limits, a token its own
- [ ] `stats_index_is_the_list`: one item per statistics route and per `stats` command, with the `meaning` that the document of the question carries; with the census off the questions that need it have `available` false and their word; `bigbrotr stats --json` equals the HTTP body
- [ ] `resolve::over_http`: each row of the resolver table gives its `type` and a `links.self` that answers `200`; `nsec1…` is `400` and absent from every log line
- [ ] `links::self_repeats`: for one document of each type, a `GET` of its `links.self` gives the same document; a statistics answer with `as_of` keeps `as_of` in its link
- [ ] `relays::by_url`: `url=` gives one item with its `links.self` for a relay with a path, an IPv6 literal and a path segment `-`
