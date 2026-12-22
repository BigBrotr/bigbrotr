Title: author, coverage, query, stats and sql fit 80 columns; relay show names the two other views of a relay; relay list has one filter list
Type: Feature
Milestone: v0.4
Lane: app
Depends on: #702, v03-app-read-texts

**Goal.** The read commands of v0.4 follow the four rules of the first screen, as those of v0.3 do.

**Context.** `docs/spec/cli.md#first-screen`, `#author-coverage-query`, `#stats`, `#sql` (the examples, with lines of up to 278 columns: the `cite` line), `#relay` ("From v0.4 its last line names the two other views of the same relay"). #702 prints the documents of the query core; #v03-app-read-texts gives `Style` the width, the order of the columns that a table drops and the comparison line by line.

**Design.** Each renderer of #702 prints at most 80 columns at a width of 80. `author` puts one group of facts per line and wraps the list of write relays under its first item. `query` drops the `content` column first and cuts it with `…`. `coverage --by month` keeps its eight columns in 80. A `stats` table wraps its `coverage` and `complete` lines; the `cite` line is one value that a person copies, so it is printed whole on its own lines, wrapped at ` · `, and `--json` holds it as one string. `sql` cuts no cell: a row wider than the terminal wraps, and the last line says so once. `relay show` ends with `more: bigbrotr stats relay <relay> · bigbrotr status relay <relay>`. `relay list` has the filter list of the API: it gains `--q <text>` and loses `--aliases`, which is `--scope known --state alias` (`cli.md#relay`). The same pull request redraws the examples of the three sections of `cli.md` and keeps a render test on each. Out of scope: the documents, the statistics of v0.5 and later.

**Acceptance**
- [ ] `render::v04_texts_of_cli_md`: the documents of `author`, `query`, `coverage --by month`, `stats events` and `stats replication` render to their examples, line by line and space by space
- [ ] `render::first_screen_fits` holds for the five texts with a relay URL of 200 characters and an author with 30 write relays
- [ ] `render::cite_is_whole`: the wrapped `cite` lines, joined, equal the `cite` string of the document
- [ ] `relay::list_has_one_filter_list`: `relay list --q damus` lists the relays whose URL or name holds the text; `relay list --aliases` exits 2; `relay list --scope known --state alias` prints the aliases
- [ ] `render::relay_show_names_the_other_views`: `relay show <relay>` ends with the `more:` line, and both commands of it parse
