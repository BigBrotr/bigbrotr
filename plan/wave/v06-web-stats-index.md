Title: /stats is a catalogue of the questions by theme, printed from one document
Type: Feature
Labels: blocked
Milestone: v0.6
Lane: web
Depends on: #811, v06-web-stats-template

**Goal.** A reader browses every statistics question by theme and sees the answer of each now, in one page that reads one document.

**Context.** Fields provisional. `docs/spec/web.md#stats-index`: the nine themes, each with its token (the value of `theme` and the anchor); one row per question (the question in words as a link, "the answer now" with its period, a small series of 13 months where the question has one, the change on the period before); "complete to" once in the head, and in the row of a question whose table is behind; a question that this installation cannot answer says why in its row, with the words of `docs/spec/web.md#states`; a question of a later release is not listed. The question pages and their titles: #811, #v06-web-stats-template. Look: `design/study/product/stats.html`, `stats-monitor-only.html`, `stats-first-start.html`.

**Open before claim.** `GET /v1/stats`, the list of the questions with the theme and the answer now of each, is not in `docs/spec/api.md` and has no issue: the API plan (#2292) adds both, with the fields `theme` and `now`. The planner then adds the issue to `Depends on` and removes the label.

**Design.** One template that groups the items of the list document by their theme, in the order of the specification; the question titles are those of the template table. The page reads no question document. It adds its route to `shapes.toml` (#816). Out of scope: the list document.

**Acceptance**
- [ ] `web::stats_index_from_list`: on a fixture the page has one row per item of `/v1/stats`, under the theme of the item, with the answer of the item, and the handler reads no other document.
- [ ] `web::stats_index_states`: on the monitor-only shape each row of a question that needs collection says "not collected: this installation runs only the census"; on the shape with every kind at `meta` the row of the deletion requests says "not measured by this installation" with the kind; no row shows 0.
- [ ] `web::stats_index_links`: each row links a page that answers `200`, and each theme anchor of the specification exists in the page.
