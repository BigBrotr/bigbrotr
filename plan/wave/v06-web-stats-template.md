Title: Every statistics page has the question as its title, how it is counted, and what to do with its numbers
Type: Feature
Milestone: v0.6
Lane: web
Depends on: #811

**Goal.** A reader of any question page learns what the page answers, how the number is counted, and how to cite, link and download it, in the same places on every page.

**Context.** `docs/spec/web.md#stats-page`: the ten parts of the template in their order (the breadcrumb; the question in words as the title; the figures; the sentence of meaning from `meaning`; the chart with one line of denominator; "Change the question" with the period links, open on a wide screen and folded on a phone; the detail tables; "How it is counted", closed; "Use these numbers" with the `cite` string unchanged, the permalink with the cut or the sentence of a table that keeps only its last state, JSON, CSV, the SQL recipe, the CLI command; related questions). `docs/spec/web.md#context-rule` (the sentences that explain a number stand once, in "How it is counted"). `docs/spec/web.md#pages` (permalinks). Fields provisional: `meaning` on the v0.4 and v0.5 documents (I10), `format=csv` on a statistics route, `compare=`; a part whose field or parameter does not exist is not drawn. The six pages, their forms and tables: #811. Look: `design/study/product/stats-*.html`.

**Design.** The statistics template of #811 becomes the one layout of every question; per question one small table gives the title, the theme, the related questions and the text of "How it is counted" (template text). Out of scope: the index (its own issue); the v0.8 and v0.10 pages, which take the template when they are built.

**Acceptance**
- [ ] `web::stats_template_parts`: each of the six pages has the ten parts in order; the title is the question of its table; a part with no field (`meaning` absent, no CSV route) is not in the page.
- [ ] `web::stats_use_these_numbers`: the block holds `cite` byte for byte, the JSON address, the CLI command of `cite`, and for a question kept per insert day a permalink with `as_of` equal to `cut.ins_max` whose page gives the same table; for active-authors and overlap it holds the sentence of the last state and the SQL recipe link, and no permalink.
- [ ] `web::stats_how_counted`: "How it is counted" is a closed disclosure, open with `tables=open`, and the page has no paragraph between a block head and its chart but the line of meaning.
- [ ] `web::stats_period_links`: the period links change only `since`, `until` or `month` of the URL, and each resulting URL is accepted by the route of the question.
