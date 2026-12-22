Title: relay_census_day counts the relays per value of each census fact for each ended day, declared and measured values apart, equal to a direct count
Type: Feature
Labels: critical
Milestone: v0.5
Lane: data, census
Depends on: #733, v05-schema-questions, #2256, #2258

**Goal.** With `relay_health_day`, `maintain` writes for each ended UTC day how many relays have each value of each fact, each row with its denominator.

**Context.** `docs/spec/statistics.md#relay-census-day` (the table of dims, the two scopes, the rule of a missing value, the 7-day window), `#reach-cut` (a day is ready when the round that crosses its end has finished), `docs/spec/data.md#census-derived` (`relay_health_day`, #733), `docs/spec/census.md#checks`. The facts of a NIP-11 document: `docs.facts` (#2256); the mapping of a check row to the fields of the relay document: #2258.

**Design.** `jobs::stats::census_day`: for day D it reads the `relay_health_day` rows of D, the latest census check of each type per relay or host in the 7 days up to the end of D, their `docs`, `certs` and `ip_info` rows, builds each value with the function that builds the same field of the relay document, counts in Rust and writes the rows of D in one `INSERT`. The step runs after the `relay_health_day` step of D; a rebuild runs it for every day. Ordinary edges: a CDN address (country `cdn`, in `addresses_cdn`), a relay with no check in the 7 days (only in the registry dims), a day with no answered round (`answered` has `all` = 0). Out of scope: the view, the documents, a dim for the numeric limits.

**Acceptance**
- [ ] `relay_census_day_equals_direct`: a fixture of 8 relays (two software names, a Tor relay, a relay on a CDN address, one with no document, an alias, a `dormant` relay, one that answers only on IPv6); every row of both scopes equals a count written apart from the census rows
- [ ] `relay_census_day::declared_and_measured_apart`: a relay whose document states `auth_required` false and whose `read` check failed with `auth-required` is in no `requires` row and in the `read` row `auth-required`
- [ ] `relay_census_day::multi_valued`: a relay that declares 10 NIPs is in 10 `nip_declared` rows, each with `counted` = the relays with a document, and once in `all`; a document with no `software` is in `counted` and in no `software` row; the headline `relays_answered` of `headline_log` equals the row `all` of scope `answered`; the `operator` row of a key that two relays state counts 2, and a key of one relay counts under `''`
- [ ] `relay_census_day::day_after_its_round`: with a test clock, the step of D runs only after the round that started before the end of D has finished, and a second run writes the same rows
