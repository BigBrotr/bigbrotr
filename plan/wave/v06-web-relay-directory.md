Title: The relay list has a directory view with presets, new filters and a compare form
Type: Feature
Milestone: v0.6
Lane: web
Depends on: #810

**Goal.** A person who chooses a relay reads `/relays?view=directory`: does a relay answer, how fast from here, does it take writes, does it keep events, who writes there.

**Context.** `docs/spec/web.md#relay-list`: the two views of the one list by `view` (an anonymous reader opens on `directory`, a token holder on `collection`); the columns of the directory (health; "open, median 24 h" with "tor" or "edge", sorted only inside one network; "software, NIPs" with a tested NIP in the strong weight; and, each when its field exists: "reachable, 30 d", "access", "writes", "keeps", "declared by", and for a token holder the flag line); a column whose field is not in the document is not drawn; the presets as links with their query (`network=tor`, `nip=77`, `nip=50`, `requires=payment`, `sort=events_30d`); the filters of the API with `requires` and `q`; the sort (`reachable_share` when the document has `reach`, before `events_30d`); a box per row and "Compare the ticked relays", a GET form to `/relays/compare`; "What the columns count"; CSV with the columns of the view. Fields provisional: "reachable" (relay reach), "access", "writes", "keeps" (q-119), "declared by" (I7), the flag (q-144). The list, its totals and its words: #810. Look: `design/study/product/relays.html` (the view Directory).

**Design.** The list template of #810 takes the view as a parameter and draws its column set from one table of (head, field, cell partial); the presets are a constant list of query strings. `web::hostile_content_is_inert` has the view in its list. Out of scope: the page `/relays/compare`.

**Acceptance**
- [ ] `web::directory_fields`: on 20 relays (one behind a CDN, one on Tor) each cell of each column whose field `/v1/relays` has equals that field, with "edge" and "tor"; the strong weight marks exactly the tested NIPs.
- [ ] `web::directory_default_view`: `/relays` opens on `view=directory` for an anonymous request in `public` mode and on `view=collection` with a session; each view links the other and keeps the filters; with no `reach` in the document the directory is sorted by `events_30d`.
- [ ] `web::directory_missing_columns`: with a document that has no `reach`, no access, no write and no retention field the columns "reachable", "access", "writes" and "keeps" are not in the page, and the page holds no empty column.
- [ ] `web::directory_presets_and_form`: each of the five presets is a link with its query of the specification, and `/v1/relays` accepts it; ticking two rows and sending the form gives `/relays/compare?r=…&r=…` with the two URLs.
