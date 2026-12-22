Title: /relays/compare puts two to four relays side by side, each number with its own base
Type: Feature
Milestone: v0.6
Lane: web
Depends on: #810, #787

**Goal.** A reader compares two to four relays on one page that reads only documents that exist.

**Context.** `docs/spec/web.md#compare`: one column per relay, one row per fact, in the six groups of the fact sheet of `docs/spec/web.md#relay`; per pair the overlap in words from the stored pair (`relay_a` and `relay_b` of `/v1/stats/overlap`), "not in the stored set" with SQL recipe 13; the health strips on one time axis; a latency row only when every relay is on one network, else "not compared across networks"; a relay that is not in the registry: "not known here" with the URL rules; one relay, or more than four: the page says how many it takes; the reads (per relay `/v1/relays/{relay}` and `/v1/stats/relays/{relay}`, per pair the overlap: 5 for two relays, 14 for four, at most 4 at a time, `docs/spec/web.md#speed`); the phone form. It is the third tab of Relays. The fact sheet partials and the relay page: #810; the overlap document: #787; the strips: #807.

**Design.** One handler that takes the `r` parameters, reads the documents of each relay through the core, and one template that reuses the cell partials of the fact sheet. The page has no query of its own. It adds its route to `shapes.toml` (#816), and `web::hostile_content_is_inert` has it in its list. Out of scope: the compare form of the list (the directory issue).

**Acceptance**
- [ ] `web::compare_cells_equal_documents`: for two relays each cell equals the field of that relay's document, and each share has its base beside it.
- [ ] `web::compare_overlap_words`: for a stored pair the two sentences hold `a_in_b` and `b_in_a` of `/v1/stats/overlap?relay_a=&relay_b=`; for a pair outside the stored set the page says "not in the stored set".
- [ ] `web::compare_networks`: with one clearnet and one Tor relay the latency rows say "not compared across networks".
- [ ] `web::compare_inputs`: with one `r` or with five the page answers `200`, says that it takes two to four relays and draws no table; with two relays of which one is not in the registry, that column says "not known here" and the other column is drawn.
