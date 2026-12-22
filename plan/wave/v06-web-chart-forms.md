Title: SVG ranked lists, cumulative curves, small multiples, stacked columns and the tile series are drawn by the server, each with a table twin
Type: Feature
Milestone: v0.6
Lane: web
Depends on: #806

**Goal.** `web::chart` gains the forms that the home, the kind pages and the statistics catalogue need, on the same partial and under the same rules as the forms of #806.

**Context.** `docs/spec/web.md#charts`: the table of forms (a ranked list with position, name, value, share, the position of the period before and a last row "others"; a cumulative curve as a step line on a log x axis with marks at 50 %, 90 % and 99 %; small multiples, one small chart per series on one x axis; stacked columns where the parts make a whole) and the rules of every chart (no stacked area; at most four lines in one chart; direct labels; counts from zero; a log scale says so). `docs/spec/web.md#home` (the small series of a tile: 13 months, the last point marked, a month with low coverage as a hatched mark with its height). `docs/spec/web.md#technology` (geometry in SVG attributes; "The numbers"). Look: `design/study/data.html` (the new forms) and their names in `design/study/tools/charts.py`. The chart module and its tests: #806.

**Design.** `web::chart::{ranked, cumulative, multiples, stacked, tile_series}` take typed rows and return the partial of #806: the SVG with classes and attributes only, the table, the source line, the wide and narrow forms. A ranked list is a table with a bar per row, so it is its own twin. Out of scope: the pages that use them.

**Acceptance**
- [ ] `chart::ranked_list`: 25 rows give 20 rows and one row "others" whose share makes the shares add up to 100 %; a row that was at position 5 in the period before reads "+2" at position 3, and a new one "new".
- [ ] `chart::cumulative_marks`: on a fixture where 5 relays hold 50 % and 41 hold 90 %, the curve has its marks at 5 and 41 with those labels, the x axis says "log scale", and the last point is 100 %.
- [ ] `chart::multiples_share_x`: six series give six charts with one x axis and each its own y axis from 0 with its maximum labelled.
- [ ] `chart::stacked_parts_add_up`: per column the heights of the parts add up to the height of the total within 1 px, and the table has one column per part.
- [ ] `chart::table_twin_equals_marks` and `chart::geometry_is_attributes` pass for the five new forms.
