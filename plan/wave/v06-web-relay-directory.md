Title: The relay list has a directory view with presets, new filters and a compare form
Type: Feature
Milestone: v0.6
Lane: web
Depends on: #810

**Goal.** A person who chooses a relay reads `/relays?view=directory`: does a relay answer, how fast from here, does it take writes, does it keep events, who writes there.

**Context.** `docs/spec/web.md#relay-list`: the two views of the one list by `view` (an anonymous reader opens on `directory`, a token holder on `collection`); the columns of the directory (health; "reachable, 30 d" with its hours; "open, median 24 h" with "tor" or "edge", sorted only inside one network; "access"; "writes" from the write probe, "not tested" when it is off; "keeps"; "declared by"; "software, NIPs" with a tested NIP in the strong weight; the flag line); a column whose field is not in the document is not drawn; the presets as links; the filters `access`, `writes`, `keeps` and `q`; a box per row and "Compare the ticked relays", a GET form to `/relays/compare`; "What the columns count"; CSV with the columns of the view. Fields provisional: "reachable" (relay reach), "keeps" (q-119), "declared by" (I7), the flag (q-144). The list, its totals and its words: #810. Look: `design/study/product/relays.html` (the view Directory).

**Design.** The list template of #810 takes the view as a parameter and draws its column set from one table of (head, field, cell partial); the presets are a constant list of query strings. Out of scope: the page `/relays/compare`.

**Acceptance**
- [ ] `web::directory_fields`: on 20 relays (one behind a CDN, one on Tor, one with the write probe off, one that requires payment) each cell of the view equals its field of `/v1/relays`, with "edge", "tor", "not tested" and "payment".
- [ ] `web::directory_default_view`: `/relays` opens on `view=directory` for an anonymous request in `public` mode and on `view=collection` with a session; each view links the other and keeps the filters.
- [ ] `web::directory_missing_columns`: with a document that has no `reach` and no retention field the columns "reachable" and "keeps" are not in the page, and the page holds no empty column.
- [ ] `web::directory_presets_and_form`: each preset is a link whose query string the API accepts; ticking two rows and sending the form gives `/relays/compare?r=…&r=…` with the two URLs.
