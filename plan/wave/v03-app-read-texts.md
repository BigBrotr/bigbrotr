Title: relay list, relay show, their session and check lists and event fit 80 columns
Type: Feature
Milestone: v0.3
Lane: app
Depends on: v03-app-status-first-screen, v03-app-relay-commands

**Goal.** The read commands of v0.3 follow the four rules of the first screen on a terminal of 80 columns, and a wider terminal gets more columns of a table, never longer lines.

**Context.** `docs/spec/cli.md#first-screen` (rule 1: a wider terminal gets more columns; a long value is cut at its end with `…`), `#relay` and `#event` (the examples, which `crates/bigbrotr/src/render/golden_texts.rs` reads). Today the renderers ignore the width: `relay list` is 100 columns wide, `relay show` up to 199, `event` up to 136. The `cli` service gets `COLUMNS` from the terminal with #564.

**Design.** `Style` gains the width: `COLUMNS` when it is a number, else the size of the terminal, else 80. A table has an order of columns to drop: `relay list` at 80 prints URL, state with its mark, health, class and RTT; `SEEN 30D` comes from 96 columns and `SEEN ONLY HERE` from 120. A line of `relay show` and of `event` puts one group of facts per line and wraps a list under its first item; an id on its own line is never cut. The state of a relay and the presence of an event carry their mark (`●`, `◐`, `○`, `◌`). The texts take the words of the vocabulary: `OPEN P50`, `ON NO OTHER`, `received`, `gone`, `coordinate`. The two lines of `render/event.rs` and `render/relay.rs` that name a repository file name the page of the site. The same pull request redraws the examples of `cli.md#relay` and `#event` at 80 columns, removes their lines `Built today:` and keeps the render tests on them. Out of scope: the lines of v0.4 and v0.5, which their issues add in this shape.

**Acceptance**
- [ ] `render::golden_texts`: the documents of `relay list`, `relay show`, `--sessions`, `--checks`, `event` and `event --absence` render to the examples of `cli.md`, line by line and space by space, at a width of 80
- [ ] `render::read_texts_use_the_vocabulary`: no text of `relay list`, `relay show` and `event` holds `RTT`, `SEEN ONLY HERE`, `copies`, `stopped` or `address `
- [ ] `render::wider_terminal_adds_columns`: `relay list` at 80, 100 and 120 columns prints 5, 6 and 7 columns, and no line is longer than the width
- [ ] `render::first_screen_fits` holds with a relay URL of 200 characters (cut with `…`) and an event with 40 tags
- [ ] `render::relay_list_pipe_has_every_field`: in a pipe, `relay list` prints every field of each row, tab-separated, uncut
