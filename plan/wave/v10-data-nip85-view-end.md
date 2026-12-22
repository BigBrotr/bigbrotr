Title: A NIP-85 view that ends says so with its old key, and the kind 0 of a view carries its facts as tags, a picture and a page that clients can show
Type: Feature
Labels: critical
Milestone: v0.10
Lane: data, census
Locks: docs
Depends on: #882, #895, #897, #899

**Goal.** A reader that named a service key in its kind 10040 learns that the view ended and which key follows; a program reads the seeds and the cut of a view without parsing prose.

**Context.** `docs/spec/nip85.md#signing` (the end of a view: one kind 62 per push relay, a last kind 0), `#kind-0` (the tags of the run, `picture`, the rule of dates, OpenGraph on the page), `#serve`. #882 signs a run, #895 pushes, #897 serves, #899 writes the page.

**Design.** In the signing of #882, when the run's service key differs from the stored one: sign, with the old key, one kind 62 per relay of `[rank.publish] relays` (`created_at` T, key `62:<relay URL>`, pushed only to the relay that it names) and a last kind 0 (`created_at` T + 1, the text of `#signing`); these rows of the old key go when all are delivered, or 7 days after T; with no listed relay the last kind 0 stays 7 days. A view that returns at the `as_of` at which it ended dates its events T + 2n (`#signing`). It replaces the ends of the boxes `nip85::kind0_and_new_view` (#882) and `own_events::nip85_empty_list_pushes_nothing` (#895), which say that no row of the earlier key is left. The kind 0 of every run carries the tags of `#kind-0` from its `rank_runs` row, and `picture`. The page `nip85/1` gets OpenGraph tags and the sentence on dates. Hostile, race and restricted cases: with no push relay there is no kind 62; a second change of seeds within the 7 days ends each old view on its own. Out of scope: a per-user view.

**Acceptance**
- [ ] `nip85::view_end_is_said` (fixture graph, replay relays): after a change of seeds the replay relays hold one kind 62 of the old key that names them and a kind 0 dated one second later with the new npub; the old rows are gone after the deliveries, and after 7 simulated days when a relay never answers; seeds changed and changed back at one `as_of`: a relay that keeps NIP-62 holds every assertion of the returned view
- [ ] `nip85::kind0_run_tags`: the tags `algorithm`, `seeds_hash`, `seed`, `as_of`, `ins_day`, `nodes`, `edges`, `floor`, `controller` equal the `rank_runs` row and the seeds; no `p` tag; `picture` is the constant
- [ ] `docs/guide/check` passes with the page `nip85/1`: it has `og:title`, `og:description` and `og:image`, and the sentence that the kind 0 dates every assertion
