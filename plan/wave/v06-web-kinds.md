Title: /kinds lists the kinds this installation saw, and /kinds/{kind} is the page of one kind
Type: Feature
Labels: blocked
Milestone: v0.6
Lane: web
Depends on: #811, v06-web-chart-forms

**Goal.** A reader who asks how much a kind is used, by how many keys and where it is held finds one page per kind, and every page that names a kind links it.

**Context.** Blocked until the kind registry (q-109) and authors per kind (q-110) of the statistics plan have their issues: the planner adds them to `Depends on` and removes the label. Fields provisional. `docs/spec/web.md#kinds`: `/kinds` (one table from the registry: kind, name, defining NIP, family, the level here, the events of the last complete month with the change, the keys that signed it, a small series; sorted by events; a filter by family; `format=csv`); `/kinds/{kind}` (title, facts, the figures, events per month, keys per month, where it is held, the link to the latest events); a kind at `skip`; a number with no name in the registry; an encrypted kind for an anonymous reader (`docs/spec/web.md#encrypted`). `docs/spec/web.md#pages` (`kind 1` is a link wherever a page names it). `docs/spec/web.md#home` (the box takes a kind: built by #809). Charts: #806, #v06-web-chart-forms; the statistics documents by kind: #811.

**Design.** Two templates; the kind page reads the statistics documents with `kinds=K` and the registry; the kind link is one helper of `web::fmt` that every page uses. Out of scope: the registry and the documents of q-109 and q-110.

**Acceptance**
- [ ] `web::kinds_table`: on a fixture with five kinds each row equals the registry and the fields of the month, sorted by events; the family filter keeps the rows of one family.
- [ ] `web::kind_page`: for kind 1 each figure and each row equals its field of the documents read with `kinds=1`; the page links `/events?kinds=1`.
- [ ] `web::kind_states`: a kind at `skip` says "kind 20001 is not collected by this installation (level `skip`)" and has no chart; a number with no registry row shows its counts and "no name in the kind registry of this release"; `/kinds/70000` is `404 not-found`.
- [ ] `web::kind_links`: on the event, author and statistics pages of a fixture each kind name is a link to its kind page.
