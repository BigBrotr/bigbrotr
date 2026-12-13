# BigBrotr product design: the specimen

Working name of the design: **Plain Sight**. The name is internal. It never appears in the product.

This file holds the rules behind the specimen pages, the decisions with their reasons, and the critique of the earlier material. The pages show the rules; they must not contradict this file. Values are in `system/tokens.css`. Names and interfaces are on the page `names.html`, which is the contract for them.

Status: the owner approved the direction. Stage 2 builds the full system in it. Every number on the pages is a mockup unless it is marked measured.

- [1. The direction](#1-the-direction)
- [2. The seven rules](#2-the-seven-rules)
- [3. Identity](#3-identity)
- [4. Colour](#4-colour)
- [5. Type](#5-type)
- [6. The lens and the marks](#6-the-lens-and-the-marks)
- [7. Space, lines, shape, motion](#7-space-lines-shape-motion)
- [8. Words](#8-words)
- [9. The terminal](#9-the-terminal)
- [10. The web interface, documents and API](#10-the-web-interface-documents-and-api)
- [11. Data graphics](#11-data-graphics)
- [12. Names and interfaces](#12-names-and-interfaces)
- [13. Decisions](#13-decisions)
- [14. Critique of the earlier material](#14-critique-of-the-earlier-material)
- [15. Where the design strains, and what is not verified](#15-where-the-design-strains-and-what-is-not-verified)
- [16. Questions for the owner](#16-questions-for-the-owner)
- [17. Files and checks](#17-files-and-checks)

## 1. The direction

BigBrotr watches what is in plain sight and shows it plainly: **it says what it saw, where, when and how, and it says just as clearly what it did not see.**

The product is a record that a person can check. So the design is the design of a careful record: the stored value looks different from the words about it; unknown has its own sign and is never drawn as zero; every figure names the view it comes from and the time it is true for. The name and the mark are a joke about surveillance. The design does not repeat the joke. There are no viewfinder corners, no recording light, no control-room theatre.

Why this direction and not another: the three things that only this product has are provenance, the difference between "not seen" and "unknown", and the public views anyone can query. A style that does not show these three would fit any dashboard. This one cannot be moved to another product without losing its reasons.

## 2. The seven rules

1. **Mono is the record.** A value that BigBrotr stored or measured is in the mono face: a number, an id, a URL, a time, a kind, a closed-list word such as `live`. Words about the record are in the text face. A mono word in a sentence has no ground and no padding: the face alone marks it, so a comma or a bracket stands beside it as beside any word.
2. **Unknown is not zero.** Four states of the lens on every surface: full (seen), half (partly), ring (looked, saw nothing), dotted (did not look). The dotted state is a hatch where a state fills an area. Unknown always has a word and, where there is room, the reason. It is `null` in JSON.
3. **Every figure names its source.** A block of the web interface ends with a source line: the public view, "as of" the time, a link to the query. A terminal answer carries the time in its header. A chart has the same line.
4. **One violet.** Violet is the brand and the only accent. It means a link, the focus ring, the selected thing. It is never a state and never decoration.
5. **Rules, not boxes.** A block starts with one ink rule and uses hairlines inside. No cards, no shadows, no gradients, no pills.
6. **Text first.** The terminal is the first surface. A web page is the same facts with links. Pages work with no script. Ids are shown in full on their own page.
7. **Plain words.** Simple Technical English. A message says what happened, why with the numbers, and what to do next as commands. A refusal ends with the state that was left.

## 3. Identity

The subject is the owner's drawing: the ostrich of Nostr with a camera on its head. It is the one joke of the product. The foundations page shows the construction, the sizes and the wrong uses.

- **The mark is redrawn as geometry**, on a grid of 96 units, by `tools/mark.py`. The old vector was a machine trace of the 790 px bitmap: 1,540 nodes, 30,542 bytes. The redraw has 70 nodes in 1,771 bytes (`mark.svg`). The filled areas overlap the owner's drawing at 0.971 (intersection over union): 0.941 for the camera, 0.925 for the front of the camera, 0.987 for the ostrich alone. The foundations page takes these numbers from the files.
- **One gap**, G = 1.5 units, separates hood, body and mount; half of it stands between the stem of the mount and the head, so that the stem still shows at 48 px. The camera axis falls 1 in 4. The ostrich is one closed path of nine nodes, with the eye as a hole.
- **The front of the camera follows the owner's drawing.** The camera is seen from the side and from below. The hood ends in one arc and shows its open underside: a 45° edge, a strip of 1 unit and an inner arc, which leave a pointed hook. The lens is four ovals (cap, hole, ring, glass) that lean 6° more than the camera; the ring is open at the top left and has round ends. Simplified: every curve is an arc or an oval with numbers on the quarter unit, the ovals share one lean, each end of the ring is one curve, and the hood, the body and the mount keep their numbers (the top and the bottom of the camera are 0.25 units from the original). A first redraw had a lens of concentric circles, seen from the front: overlap 0.806 for the camera and 0.462 for its front. The owner rejected it.
- **Three forms.** The *mark* is the drawing on its violet tile: the default. The *glyph* is the drawing alone in the colour of the text around it, from 48 px up. The *small cut* is the head and the whole camera, enlarged: 20 to 47 px, with the lens as one leaning oval and the mount as one block. The *16 px cut* is simpler again (hood and body are one block): 16 to 19 px and the favicon. The ostrich and the camera both read at 16 px.
- **Sizes.** The mark holds down to 48 px. Sizes under each minimum are drawn on the page and marked "too small", so that the reason for the rule can be seen.
- **Colours of the mark** are fixed and do not follow the theme: violet `--bb-violet`, white `--bb-white`, night `--bb-night`. Tiles: violet (default), night (where violet is too loud), white (on violet, on photos, in print).
- **The wordmark** is "BigBrotr" in the text face at weight 700, tracking −0.02 em, as outlines, so it needs no font. Two capitals, as the owner writes it; `bigbrotr` in lower case is the command, the crate and the file; `bb` is only the SQL database.
- **Lockups**: the mark and the wordmark, horizontal (default) or stacked, each for light and dark grounds. Every distance is a share of M, the side of the tile. Clear space is 0.25 M on every side.
- **Favicon and app icon.** The favicon is the 16 px cut. Its crop holds the whole camera and the whole head with the same space at the left, at the right and above the camera (about 1 px at 16 px); the neck runs out of the bottom edge; the eye is 2 × 2 px on the pixel grid. A tighter crop was rejected: it cuts the head behind the eye. The small cut as the favicon was rejected: it turns grey at 16 px, and one SVG file cannot change with the screen. The app icon is the mark; a round mask keeps the whole drawing.
- **The share image** is 1200 × 630, on night: the mark, the name and one sentence.
- **Never**: rotate, stretch or mirror the mark; draw it in a state colour; add a shadow, a glow, a gradient or an outline; put the glyph alone on a photo; use the mark below 48 px or a small cut above 47 px; write the name in another case or spelling.

## 4. Colour

- **Neutrals** are cool greys with a little violet in them. They carry almost every pixel. Light: page `--bg`, raised `--surface`, inset `--well`. Dark has its own values; it is not the light theme inverted.
- **Violet** (`--accent`) is the brand colour of the mark, used as the one accent. In the dark theme it is a lighter violet so that it keeps 4.5:1 as text.
- **States** have three colours: `--ok` green, `--warn` amber, `--err` red, each with a soft ground. The colour sits on the lens or the mark, never on the word: the form and the word carry the state, on the web as on the terminal. Unknown has no colour: a muted lens and the hatch.
- **The bar** at the top of every page is night in both themes. It holds the mark, the name and the places. The mark is 24 px there, under the smallest size of the full drawing, so it is the small cut in the ink of the bar; the name stays at every width. The bar is the only large filled area of the interface; small filled areas are the one primary button, the notices and the terminal picture.
- **The terminal picture** is night in both themes. It shows the output on one dark ground. A real terminal uses the reader's own colours; the terminal page measures the 16 ANSI colours on stock themes.
- **Data colours** belong to data. Interface parts never borrow them. The palette and its measurements are on the data graphics page.
- **Measured, not assumed.** `study/tools/build.py` computes the contrast of every pair in its list with the WCAG 2 formula, prints the table into the foundations page, and fails the check when text is below 4.5:1 or a line or data mark is below 3:1. Lowest measured text pair: 5.10:1 (`--ok` on `--well`, light). Lowest line pair: 3.22:1 (`--line-strong` on `--well`, light).
- Themes: a page follows `prefers-color-scheme`. `data-theme="light"` or `data-theme="dark"` on any element forces a theme inside it. The product needs no script for themes.

## 5. Type

- **Text face: Atkinson Hyperlegible Next** (variable, 200 to 800; used at 400, 650, 700). **Mono face: Iosevka Fixed** (400 and 600). Both are under the SIL Open Font License 1.1 and are served from `system/fonts/` (four files, 108 KB in all; the files are cut down to the characters the product prints). Two more files of about 1 KB each hold the drawn signs (section 6) for the two faces.
- Why these two: both are drawn so that one character is not taken for another (`0 O`, `1 l I`, `5 S`, `8 B`). The record is full of ids, keys and URLs that people compare by eye. Iosevka is narrow, 0.5 em per character: a 64-character event id is 448 px wide at 14 px (538 px in a 0.6 em mono), and with the sign files it has every character the product prints, so a terminal picture and a table need no fallback font. The build reads every character of every page and fails when a shipped font does not hold it.
- Sentence case everywhere. No all-caps labels, no letter-spaced labels.
- Sizes in px, a closed scale: 44 display (documents only), 30 page title and the one large figure of a block, 21 section, 16 reading and sub-section, 14 interface, 13 labels, 12 source line and tags. Nothing is smaller than 12 and no other size exists; mono inside a sentence is 0.94 em, so that its x-height is the x-height of the text face.
- Line heights are whole pixels, one for each size: 48 for 44, 36 for 30, 26 for 21, 22 for a 16 px heading, 26 for 16 px reading text, 20 for 14, 18 for 13, 16 for 12. A terminal picture and a code block stand on a pitch of 20 px.
- Mono has two weights, 400 and 600, and never takes the tracking of a heading.
- Reading text is at most 68 characters wide: the measure is 31 em of the text face (`--measure`), which gives 62 to 70 characters in a line. The build measures the longest line of every text and fails over 75.
- Mono never uses ligatures.
- Numbers, units, times, ids: see the table "Numbers, units, times, ids" on the foundations page. In short: exact counts with separators; a unit after a space, in the text face; times in UTC that say so; an id in full on its own page and cut only at the end in a list; `0` for a counted zero; a word for unknown; `–` only for not applicable.

## 6. The lens and the marks

- The camera of the mark has one lens. The mark shows it from the side, as ovals; the state sign shows it from the front, as a ring. The lens is the only state sign of the product. Its four forms differ in shape, so they read with no colour.
- One mapping for every closed list of the names page:

| List | Full | Half | Ring | Dotted | No lens |
|---|---|---|---|---|---|
| relay `state` | | | | | active, dormant, alias, blocked |
| relay `health` | up | flaky | down (red) | unknown | |
| `presence`, and a lookup | served | announced (no colour) | absent, not found (no colour) | unknown | |
| check `status` | ok | | fail (red); skip (muted) | unknown | |
| session `status` | ok | interrupted, saturated, refused, budget; open (no colour) | refused_auth, refused_size, refused_age, violation, inconsistent (red) | | |
| role `state` | running, idle | | stopped (muted); stale (red) | | |
| `verdict` | ok | warn | fail (red) | | |

- The lists and their lens come from one mapping, `LISTS` in `tools/names.py`, which follows the vocabulary of `docs/spec/README.md`. The names page, the foundations page and the web templates read it.
- The word beside the lens is the value of the list, written exactly as it is stored: `absent`, `refused_size`. A reader can type what they read into a filter. A sentence or a heading uses plain words ("absent on 12 relays").
- A `method` (`live`, `req`, `neg`, `import`) is not a state. It is a mono word, and a marker shape in a chart.
- Three marks for messages, the same on the terminal and the web: `✓` done, `!` warning, `✗` error or refusal.
- **Every sign is drawn once.** `tools/signs.py` holds the lens in its four forms, the three marks, the arrows and the star, on a box of 12 units, as filled shapes. A web page uses them as SVG (`system/signs.svg`, 1 unit is 1 px), a chart uses the same symbols, and the two faces take the same shapes for the characters `● ◐ ○ ◌ ✓ ✗ ← → ↑ ↓ ★` from two small font files. So a sign is never a character of a font of the reader's system, it prints with grounds off, and it takes the text colour in forced colours.
- **The colour of the ring.** Red for a relay that is down, a check that failed, a session that was refused and a role that an error stopped. No colour for a relay that was asked and did not have the event, and for a lookup that found nothing: not found is an answer, not an error. Muted for a dormant relay and for what the operator stopped.
- The hatch means "BigBrotr did not look". It is one tile of 6 × 6 px with a 1 px line on the diagonal in `--line-strong` (`--hatch`), so its lines are even at 1× and at 2×; the charts use the same tile. A hatched area is at least 24 px wide after its words. It never stands without its words. It is never a texture and never a value.

## 7. Space, lines, shape, motion

- Space moves in steps of 4 px: 4, 8, 12, 16, 24, 32, 48, 72.
- The widest content is 1160 px. A wider window gets more margin. At 390 px a page has one column; a table of more than four columns becomes rows of facts or scrolls inside its own box. The page never scrolls sideways.
- Three lines: the ink rule (2 px, a whole number so that it is heavier than a hairline on every screen; a softer ink in the dark theme) starts a block; the strong line (1 px, 3:1) is under a table head and around a control; the hairline (1 px) is between rows and above the source line.
- Radius: 2 px on controls, code and notices. Blocks, tables and charts have square ends.
- No shadow. Nothing floats: the interface has no menus, no dialogs and no toasts.
- Focus: a 2 px violet outline, 2 px away, on every link and control; 2 px inside where a box would cut it (the bar, tabs, a side list). On the night bar it is the light violet.
- Selected has one sign: ink words and a violet line of 2 px (under a tab, a filter or a place; at the left of a table row, on the soft violet ground; the text of the selected row stays in the columns of the other rows). No fill and no change of weight, so nothing moves.
- A box that scrolls sideways says "scrolls sideways" inside itself, and only while it can scroll. A table of two or three columns keeps its own width and does not scroll; a table of four or more is at least 640 px wide. From 380 px of window width the first column of a table that scrolls stays (on a phone as narrow as its content): no cell shows at its left, every other column can be seen whole beside it, and while the table is scrolled a line marks the right edge of the column, so that a value half under it reads as cut. Under 380 px there is no room for it, and the whole table scrolls. The caption of a table that scrolls is as wide as the box and stays. A cell with a long stored value holds 14 letters at least; a host breaks after a dot before it breaks inside a word. The SQL of a source line wraps inside its box.
- A dot between two things (" · ") ends a line and never starts one: the page writes a no-break space in front of it.
- Paper: signs are shapes and print; a part that forces a theme prints on its own ground; a terminal picture prints as ink in a line. A heading and the head of a card stay on the sheet of what they name (each holds 240 px of the sheet under it), a caption on the sheet of its picture, a tone rule with its example. A notice, a chart, a terminal picture, a code block with a name line, a table row and a list item stay whole; a card breaks between its rows, a bare code block between its lines with six lines at least on each sheet, so a block of fewer than twelve lines stays whole; the page grid is one column. Not solved (seen in the A4 prints of Chromium): a tall chart, terminal picture or named code block leaves a blank band above it; a footer can stand alone on the last sheet; a heading with its lede can end a sheet when the block after it is tall; a code block of about ten lines and the note under a table can still break, with fewer than six lines on one side.
- Forced colours: the selected row has a 2 px outline in the system colour, 2 px outside the row, clear of its first and last letter.
- Motion: only a colour change of 120 ms under the pointer. Nothing slides, fades, spins or blinks. A page that refreshes says "as of".
- The system has no card, pill, filled badge, icon set, remote avatar, modal, dropdown, toast, spinner, skeleton or toggle. The one avatar is the one web.md asks for: generated from the pubkey, never fetched. If a later surface needs one, it is designed then, with its states.

## 8. Words

- Simple Technical English: short sentences, common words, one term for one concept (the vocabulary is on the names page).
- Say what was seen and by whom: "BigBrotr saw this event on 9 relays", not "this event is on 9 relays".
- Unknown is said in words with the reason: "Unknown for relay.nostr.bg: no session covers this time."
- An error says what, why with the numbers, and the ways forward as commands that exist. A refusal ends with the state that was left: "Nothing was changed."
- Sentence case. No exclamation marks, no "oops", no "simply", no "please", no marketing adjectives.
- The surveillance joke stays in the name and the mark. Product text never plays with it.

## 9. The terminal

The page `terminal.html` shows every rule on a real session. In short:

- **One source, three ways.** Each session is one file in `tools/sessions/`. `tools/term.py` renders it with colour and Unicode, with no colour, and in ASCII. The second and the third must be complete on their own.
- **80 columns always fit.** The generator counts the longest line of each way and fails on 81. A line that is redrawn stops at column 78. A wider terminal gets more columns, never wider ones. JSON and tab-separated rows are never cut.
- **Colour is an extra.** The command sends six attributes: reset, bold, faint, and red, green, yellow. Colour sits on a mark, never on a word; the generator refuses a session that colours a word. No background, no exact colour, no blue, cyan, magenta or bright colour. The brand violet is not in the terminal: it does not exist in 16 colours.
- **Thirteen marks, one meaning each**, each with an ASCII fallback of the same width: the four lens forms `● ◐ ○ ◌`, the three message marks `✓ ! ✗`, and `… · → – █ ▁`. The empty cell of a progress bar is a low line, never a shade: a shade would read as the hatch. `…` alone on a line means that lines were left out. No box drawing, no emoji, no spinner, no banner.
- **Which way you get.** Colour: `--color always`, or `--color auto` on a terminal with `NO_COLOR` unset and `TERM` not `dumb`. ASCII: a locale that is not UTF-8 (`LC_ALL=C`). No new flag.
- **An answer has one shape.** The first line names the object and says "as of" the time. Blocks follow, each with a bold heading at column 0 and its rows at column 2. A table header is the column name in plain words. An id is shown in full on its own line in the view of one object; in a list a long value is cut at the end with `…`.
- **A message has one form.** `✓` done, `!` warning, `✗` error or refusal. Then: what happened; why, with the numbers; "Ways forward" as commands that exist, each on its own line; and the state that was left ("Nothing was deleted."). A suggested command is not coloured; its place (column 4) finds it.
- **Exit codes are one table**: `0` done (warnings allowed), `1` an error of the environment or a refusal, `2` usage or configuration, `3` `doctor` found a problem, `4` not found, `130` stopped by Ctrl-C. "Not found" (`○`, exit 4) is not "cannot say" (`◌`, exit 1).
- **For scripts.** Outside a terminal: no colour, no bar, no redraw; a list is tab-separated rows with no header line; unknown is `null`. `--json` prints one document with a named form (`bigbrotr.status/1`); a list with `--json` is one object per line. Progress outside a terminal is one dated line every 10 minutes.
- **Logs.** A role on a terminal prints one line per event: the time, the level, the name of the event, then `key=value` fields. In a pipe the same line is JSON with the field names of the names page.
- **Measured on other terminals.** The page measures text, faint and the three colours on six stock themes. Faint fails 4.5:1 on all of them (1.9 to 4.0), so faint is never used on a word. The worst mark is yellow on the white default of xterm, 1.7:1; the state still reads, because the form and the word carry it.

## 10. The web interface, documents and API

The pages are real HTML documents in `product/`. The page `web.html` shows them at 1400 px and 390 px, light and dark, and `docs.html` shows the documents and the API reference in the same way. In short:

- **Made by the server.** HTML from `serve`, one stylesheet (`system/bigbrotr.css`), charts as SVG drawn by the server, no script, no request to a third party. The pages only read: links, one search field, pages by cursor.
- **Every page has a twin in `/v1`.** The context line under the bar gives the version, the configuration hash and "data as of"; the footer gives the JSON address of the page. A block gives the JSON address of its own data and its SQL in a disclosure.
- **One skeleton.** The night bar: the mark and the name, the places (Relays, Events, Coverage, Statistics, Map; Status and Config for a token holder), one search field for an event id, an npub, an naddr or a relay URL. The templates of `tools/web.py` draw it on every page. Then the title line, one line of short facts, up to four figures, the blocks, the footer.
- **The title line** is the kind of thing in words and its id in mono: "Event 5c8e04b7…". A 64-character id is one line when it fits, else two lines of 32 (at 16 px under 400 px, so that 32 characters fit). It is never cut on its own page.
- **A block** is: one ink rule, a head (a name and a short aside), the content, the source line. A chart carries its own source line. The source line has one order: the view, "as of" in one form (`2027-06-03 09:14:03 UTC`), JSON, SQL. A block with no twin says "no JSON"; a block read from PostgreSQL says "no SQL"; a block of steps has no source line. The links of the source line are violet like every link. The large figure of a block is 30 px (21 px under 560 px).
- **One width.** Content is at most 1160 px on 12 columns. Under 900 px a page has one column: each block takes the full width in source order. A table of things becomes a list when its block is narrower than the table needs (under 480, 620 or 960 px of block width, by the class of the table), not by the width of the window: each row is a block, its first cell is its name, and a later cell says which column it is. A value cell is one line; only words wrap. A table that compares numbers across columns keeps its columns and scrolls inside its own box, and the box says "scrolls sideways". The page never scrolls sideways.
- **States.** A lens and the value; colour is an extra. A zero is `0`. Unknown is a word with its reason. A dash means "cannot exist". A period that was not recorded is a hatched row in the table, never an empty list.
- **Cut by a link, never by a script.** "Show all 12 relays" is a URL with a twin in `/v1`. The row named by the URL is selected with CSS `:target`.
- **Content from strangers** is escaped text in mono with its line breaks. Each line takes the direction of its first strong letter. A script that the two faces do not hold falls to a font of the reader's system: it is the one place where that may happen. URLs in it are text, not links. No image is loaded. Invisible and control characters show their code.
- **Errors are pages.** Error, not found, the first start and "provenance was off" are designed: what happened, what still works, as of when, the next step as commands, the HTTP status and the problem type of the JSON twin. "Not in this record" (404) is not "the index is incomplete" (503) and not "not an id" (400). An error has two forms, chosen by what fails. When the whole route fails (not found, a bad id, a refused login, a store that does not answer), the page is the head of the route and the problem: the notice, the ways forward, the HTTP line. When one part of a route fails and the rest still answers (a field of a form, a block whose data is not there yet, a run over the memory bound), the page keeps its blocks and the notice stands in the place of the part that failed.
- **The operator view** reads PostgreSQL, so it answers when ClickHouse is down, and it says which figures are unknown then.
- **Documents and API.** A name is in mono, exactly as a person types it, and links to its entry. The API reference is made from `/openapi.json`. `/v1` always answers JSON; the page for people has its own address. JSON has one form: `format` first, 2-space indent, `as_of_ms` last, `null` for unknown.
- **Sizes.** The product stylesheet is about 101 KB (about 24 KB compressed): tokens, base, signs, charts, web and documents in one file, and a product page links nothing else. Every rule for the document pages is under the class `docs`. The six font files are 111 KB.
- **Frames.** `web.html` and `docs.html` show the pages in frames. A frame is at scale 1 from a 1420 px window; a smaller frame says its scale in its label. A frame is exactly as tall as its page. In a window narrower than 440 px the frame of a phone page is the window: full width, scale 1, as tall as the page at 320 px. On paper a frame is its label and its address. The README is drawn with the values of GitHub in both themes, beside its source.
- **The API index** lists full paths, and the entry that the URL names is marked.
- **One footer** on every page under the product bar, in three lines: the version and the server; "as of" and the JSON address of the page, or what the page is made from; the specimen sentence.
- **A product page says once that it is a specimen**, in its footer: "every number on this page is a mockup". Its blocks carry no tag. A specimen page mixes measured and designed numbers, so each block there says which it is.
- **Every route is drawn.** Each route of `docs/spec/web.md` has its files in `product/`, made by one module of `tools/routes/`. `web.html` lists them in a catalogue that `build.py` generates, with the state that each file shows. Print has rules; no page was printed.

## 11. Data graphics

The page `data.html` shows each chart form with its rules, at the wide and the narrow form, light and dark. `tools/charts.py` draws every chart as SVG from `tools/chart_data.py`, as the server will; a page holds a marker `<!-- chart:NAME -->` and the build fills it. In short:

- **A chart answers one question**, written above it. The forms are few: the arrival strip (when each relay first had an event), the time series (one or a few series), columns per day, coverage bands (which sessions cover which time), relay health (check × day, with the lens forms), distributions (bins that double; small multiples on a log axis), the overlap matrix, the meter, the sparkline in a table cell. There is one meter: 8 px, square, with the parts ok (solid), none (outline) and unknown (hatch); the share is in the text. A part that is not zero is at least 6 px wide, a hatched part 10 px, and the parts always fill the meter exactly. A chart draws unknown time as one hatched shape per run, at least 10 px wide; a run that cannot be 10 px wide in the smallest box of its form is not drawn, and words under the chart name it.
- **Not recorded is hatched and named.** A time with no session is never zero and never a line across the gap. The reason stands on the hatch.
- **Nothing is smoothed.** A line joins the measured points. Counts start at zero. A log scale says "log scale".
- **Arrival is measured from the first sighting**, a time BigBrotr measured, not from `created_at`, a time the author wrote. The x axis is `log10(1 + t / 0.1 s)`, so the first sighting has a place at 0. Offsets read as on the terminal: `first`, `+0.612 s`, `+11.080 s`, `+1 min 36 s`.
- **The method is a shape**: `live` circle, `req` square, `neg` diamond, `import` triangle, all filled. Colour repeats the shape; it never works alone.
- **Presence**: `served` when the relay gave the event; `announced` when it only listed the id in a `neg` set; `absent` only when a `req` or `neg` session ended `ok` over the event's `created_at`, or an audit found it gone; else `unknown` with its reason (`not_asked`, `refused`, `not_provable`, `restricted_kind`, `removed`). A live session proves arrival, not absence.
- **Direct labels, no legend box.** The last value of a series has its exact figure. Text is ink or muted, never a data colour. Violet marks only the selected thing. Time is UTC and the axis says so. Grid lines cross the value axis only: horizontal for a value on y, vertical for time on x in a chart of rows. Never both. A grid line stops for words: words in a chart stand on clean ground (a halo or a plate), and `charts.py` fails when a line runs through words or cuts them.
- **Every chart has "The numbers"**: a table with the same data in a disclosure, and a source line with the views, "as of", the JSON address and the SQL.
- **One name, two forms.** A container query at 720 px switches the wide form to the narrow one, which holds from a box of 236 px and is not the wide one made small. The words of a chart (the question, the axis names, the caption) are HTML, so they wrap; `charts.py` fails when two texts of a chart overlap or a text leaves its figure.
- **The palette is measured.** Six data colours and one for "other", per theme, in `tokens.css`. `charts.py --palette` computes the difference of each pair (OKLab ΔE × 100) for normal vision and for protan, deutan and tritan simulation (Machado, Oliveira, Fernandes 2009, severity 1.0), and the contrast on both grounds. Floors: 15 for normal vision, 8 under simulation, 6 among the four methods (which also differ by shape); every colour is at least 3:1 on the page and the surface. Worst adjacent pair: tritan `--d2` and `--d3`, 8.5 in light and 9.1 in dark. No data colour is a violet: `--d6` (tor) is a blue, 30° of hue from the accent in light and 26° in dark. Of the 21 pairs, some are under the floor and never sit next to each other: in light 2 for normal vision, 1 protan, 2 deutan, 1 tritan; in dark 5, 1, 2, 2 (the data page prints them). The page says "passes these measured floors", never "colour-blind safe".
- **The ramp** `--q1` to `--q5` is a slate grey with even steps of lightness, so that a step is never read as one of the data colours (at least 8 apart from each of them); text on a step uses `--qN-ink` and keeps 4.5:1.
- **A chart has states**, drawn on the data page: one row, the normal case, dense (the first rows, then a count of the rest), a row selected by the URL, keyboard focus, provenance off, the id index incomplete, an engine that does not answer, and empty.

## 12. Names and interfaces

The page `names.html` is the contract. It has the vocabulary, the closed lists, the grammar of the command line, the messages, the HTTP API, the SQL views, the configuration file, the metrics and logs and the code. In short:

- **One word for one concept on every surface.** The vocabulary lists each term and its meaning. A value of a closed list is spelled the same in the terminal, the API, SQL, the file and a metric label.
- **Closed lists**: relay `state` (active, dormant, alias, blocked) and relay `health` (up, flaky, down, unknown), two fields; a candidate (waiting, expired) is not a relay; check `type` and `status` (ok, fail, skip, unknown) with a `reason`; `presence` (served, announced, absent, unknown) with a reason for unknown; `method` (live, req, neg, import); `level` (full, lean, meta, skip); `provenance` (all, off); session `status`; role `state`; `verdict` (ok, warn, fail); alert `severity` (critical, warn).
- **Command line.** The tree of `docs/spec/cli.md`. A role or a check is a verb (`collect`, `status`, `doctor`). An object takes noun, then verb (`relay add`, `backup run`). A read is a noun with the name of its HTTP resource (`bigbrotr event ID`, `bigbrotr stats replication`) and prints the body of that resource with `--json`. One flag name per idea in every command; a flag takes the words of the API (`--health`, `--absence`). `init` asks four questions; `--yes` takes the defaults; there are no presets.
- **HTTP API.** `/v1/<plural noun>/{id}`; a sub-resource after `-` (`/v1/relays/wss/relay.damus.io/-/checks`); every document starts with `format` (`bigbrotr.<name>/1`) and ends with `as_of_ms`; a page is `{format, items, next, plan, as_of_ms}`; errors are `bigbrotr.problem/1` with a `type` path such as `/docs/problems#not-found`; `null` is unknown, `0` is a measured zero, a key is never left out, and a known cause is named in `missing`.
- **SQL.** Database `bb`, the views of `docs/spec/data.md`: scan views (`bb.event`, `bb.sighting`, `bb.relay`, `bb.relay_check_latest`, `bb.session`, …) and lookup views named for what they return about a key (`bb.event_by_id(id)`, `bb.sightings_of(id)`, `bb.presence_of(id, at)`). A relay is `relay_url`, its canonical URL.
- **Names carry their unit and form.** `_ms` for a time or a duration in milliseconds, `_s` for seconds, `_bytes`, `_ratio` or `share` (0 to 1), `_30d` for a window. `created_at` is integer seconds as signed; every time BigBrotr measured is integer milliseconds (`first_seen_ms`, `as_of_ms`). `delay_ms` is for `live` sightings only, and prints "< 2 s" under 2 s.
- **Configuration.** `bigbrotr.toml`: tables named after the roles and the things (`[collect]`, `[collect.kinds]`, `[identity]`, `[census]`, `[rank]`, `[resources]`, `[serve]`); only `memory` is required; one set of defaults, safe on the smallest supported machine (6 GB for BigBrotr); no presets and no machine sizes. No command writes the file after `init`.
- **Alerts, metrics, logs.** An alert is PascalCase (`DiskLow`), with severity `critical` or `warn`, and has the same name in `status`, the status page, the notification and the generated Prometheus rules; `maintain` evaluates the rules. A metric is `bb_<crate>_<what>_<unit>`, with no label per relay; a log event is `<area>.<what>` (`chain.epoch_acknowledged`) with typed fields and no Nostr bytes.
- **Code.** Crates `bigbrotr-core`, `-net`, `-store`, `-query`, `-jobs`, `-census`, `-serve`, `-replay` and the binary `bigbrotr`. A type has the vocabulary word (`Sighting`, `Session`, `Level`). The public interfaces between crates are few and named on the page.
- **Written once.** The tables that the terminal page and the names page share (exit codes, numbers and units, the closed lists with their lens, the forms of a message) come from `tools/names.py`, and the lens of each state value comes from one mapping.
- An epoch or a round number has no separators: `9121877`. A session number is written as web.md writes it: `#81,204,331`. A relay address in a list is whole, with one break after the scheme and one after character 28 of the host (an onion host, 56 characters, breaks anywhere when its column is narrower); in a chart or a sentence a host of up to 24 characters is whole, and a longer one is its first 16 characters and `…`.
- The review decisions stand: levels `full`, `lean`, `meta`, `skip`; provenance `all` or `off`; `bigbrotr prune`; only 0.x releases.

## 13. Decisions

Each row: the choice, the reason, what was rejected.

| No. | Choice | Reason | Rejected |
|---|---|---|---|
| D-01 | One direction, "Plain Sight": the design of a record that a person can check | Provenance, "not seen" against "unknown", and public views are what only this product has; each rule shows one of them | Viewfinder (control-room theatre); Signal (instrument theatre, dark only); Ledger (the record dressed as an old book) |
| D-02 | One direction at real depth, not three skins | Three skins of one layout cannot be compared as designs; depth shows whether a direction holds on every surface | A second round of A, B, C |
| D-03 | Mono is the record: stored and measured values in the mono face, words about them in the text face | The reader sees at once what is data and what is comment; values line up and can be copied | Mono for everything (hard to read as prose); mono only for code |
| D-04 | The lens of the mark is the only state sign, in four forms: full, half, ring, dotted | One sign on the terminal, the web and the charts; the forms differ by shape, so they need no colour; it comes from the mark, not from a generic icon set | Coloured dots that differ only by hue; an icon set; stamps |
| D-05 | Unknown has its own form (dotted lens, hatch, a word with the reason) and is `null` in JSON | "BigBrotr did not look" must never read as zero or as absent | A dash; an empty cell; `0`; leaving the key out |
| D-06 | A value of a closed list is written exactly as stored (`absent`, `refused_size`) on every surface | What a person reads is what they type into a filter, a query or a script | Underscores turned into spaces for people |
| D-07 | Every block ends with a source line: the view, "as of", the JSON address, the SQL | A figure that names its source can be checked; it is the plain form of the old wish to stamp facts | Viewfinder corners and stamps; a tooltip; no source |
| D-08 | One violet: the brand and the only accent (link, focus, selected) | If violet meant anything else, a link could not be found at a glance; states keep green, amber, red | Violet and amber as two brand colours (amber was also "warning"); a second accent |
| D-09 | Cool neutrals with a little violet; a light and a dark theme, each designed; the page follows the system | The record is read in documents by day and in terminals by night; a forced theme needs a script or a cookie | Warm paper neutrals; dark only; a theme switch |
| D-10 | The bar and the terminal picture are night in both themes | The bar is the one filled area and carries the brand; a terminal is dark for most operators, and one ground makes one set of measured colours | A light bar in the light theme; terminal pictures that follow the theme |
| D-11 | Rules, not boxes: one ink rule starts a block, hairlines inside, radius 2 px on controls only | Dense tables read better without frames; nothing competes with the data | Cards with borders and shadows; fake browser frames; pills |
| D-12 | Text face Atkinson Hyperlegible Next; mono face Iosevka Fixed; self-hosted, SIL OFL 1.1 | Both are drawn so that `0 O`, `1 l I` are not mistaken; Iosevka is 0.5 em wide, so a 64-character id is 448 px at 14 px, and it has every mark the product prints | Three families (display, text, wide mono); Inter with JetBrains Mono (0.6 em: an id is 538 px); Atkinson Hyperlegible Mono (no lens glyphs, 0.63 em); system fonts (columns differ per machine) |
| D-13 | Sentence case; no all-caps or letter-spaced labels; nothing under 12 px | All-caps mono labels were the hardest text on the old pages | Uppercase mono stamps |
| D-14 | Three message marks, `✓ ! ✗`, and one message form: what, why with the numbers, ways forward as commands, the state left | The operator needs the facts most when something is wrong; a fixed form can be tested | Free-form errors; emoji; colour words |
| D-15 | No motion and no script in the web interface; charts are SVG from the server | The binary serves the pages with no Node build; every state of a page is a URL | A single-page app; client charts; live refresh without "as of" |
| D-16 | The mark is redrawn as geometry (70 nodes); the front of the camera follows the owner's drawing: a pointed hood and a lens of leaning ovals | The trace was 1,540 nodes of stair steps; the view from the side and from below is what makes it a camera that looks at something | Keep the trace; a lens of concentric circles seen from the front (the first redraw, rejected by the owner); draw a new subject |
| D-17 | The small cut keeps the ostrich: head and camera, with a simpler cut for 16 px | The subject of the mark is the ostrich with the camera; a favicon with only a camera is another brand | The old small cut (camera only) |
| D-18 | The terminal is designed first, in three ways from one source, in 80 columns, with red, green, yellow on marks only | Colour is an extra that fails on stock themes (yellow on white xterm is 1.7:1); the generator proves that nothing is lost without it | Colour on words; the brand violet in a terminal; box drawing; a spinner |
| D-19 | One exit code table: 0, 1, 2, 3, 4, 130; "not found" is 4 | A script must tell "not there" from "could not look" | Per-command codes; 1 for everything |
| D-20 | Web pages are real HTML documents with one stylesheet; an id is shown in full on its own page; in a list or a sentence it is the short hex of web.md#conventions (`9d2d…f06b`), and copy gives the full id | A design that is not a page hides its problems; on its own page an id must be comparable and copyable; in a list the start and the end are what a reader compares | Sample cards; a cut id on its own page |
| D-21 | The timeline of the event page is time after `created_at`, on a log axis with ticks at 1 s, 1 min, 1 h and 1 d, live sightings only, and "< 2 s" under 2 s (web.md#event); the method is a shape | `created_at` has whole seconds and clocks differ, so the first two seconds are one value; only a live sighting is an arrival time; the method is the proof and must survive without colour | Colour by network; a linear axis; req and neg sightings drawn as arrivals |
| D-22 | Charts never smooth and never bridge a gap; a not-recorded time is hatched and named | A smoothed line and a line across a gap both show data that does not exist | Smoothed lines; zero for missing; an empty space with no word |
| D-23 | `absent` needs a history or audit session that ended `ok` over the event's `created_at`, or a recorded removal; a live session proves arrival only | Absence is a strong claim; the session is its proof. A fresh event is honestly "unknown" on most relays, and the count falls as history asks | Count an open live session as proof of absence |
| D-24 | A data palette that is measured for three kinds of colour blindness, with shape as the second carrier | A palette chosen by eye fails; the page prints the floors and the pairs that are weakest | "Colour-blind safe" as a claim without numbers |
| D-25 | Two relay fields, as the specification has them: `state` (active, dormant, alias, blocked) says what BigBrotr does with the relay, `health` (up, flaky, down, unknown) what the last rounds say; the lens is on health, state is a word | One field mixed a decision of the operator with a measurement; health from one installation must never read as the relay's fault, so it has its own word and its own lens | One `state` with eight values |
| D-26 | `sighting` is the word for "relay R had event E"; a relay's activity is counted in sightings; "copies" only where the spec counts what a relay stopped serving or the arrival delay of copies (web.md#relay) | One word in the command line, the API, SQL, metrics and code | observations, "events" of a relay |
| D-27 | Names carry unit and form: `_ms`, `_s`, `_bytes`, `_ratio`, `_30d` | No 1,000× mistake between seconds and milliseconds; a reader needs no second document | RFC 3339 strings next to integer times; bare numbers |
| D-28 | One PascalCase name for an alert in `status`, the status page, the notification and the generated Prometheus rule: `DiskLow`, `RoleDown` | The operator searches one word in every tool; the documentation anchor is the name in kebab case (`#disk-low`) | Other words in `status` than in the rules |
| D-29 | The API is `/v1/<plural noun>`, the SQL views are those of the specification (`bb.<singular noun>` for a scan, `bb.<what>_of(key)` for a lookup); errors are problem documents with a closed list of types | One vocabulary; a client and a query can be written from the same page | A mirror of the tables; one query endpoint; free error strings |
| D-30 | "live lag" for the time from receive to queryable; "delay" only for a sighting after `created_at` | Two measures had one word on the preview pages | "write delay", "lag" and "delay" mixed |
| D-31 | Every number on a specimen page is marked mockup, measured or estimate | A reader must never take a designed number for a result | Unmarked sample data |
| D-32 | The specimen lives in `design/study/` with its own tokens; the provisional `design/style/` is untouched until the owner approves | The preview and plan pages keep working; stage 2 replaces the old system in one step | Replace `design/style/` now |
| D-33 | Code has two tones, ink and muted, and no syntax colours | Colour means a state and violet means a link; a green string or a violet key would break both rules | The usual coloured syntax |
| D-34 | Under 640 px a table of text is a list of blocks; only a table that compares numbers scrolls sideways, and its box says so | A phone reader must not lose a column out of sight without a sign | Every wide table scrolls; smaller text |
| D-35 | A share of rows, relays or time has one decimal; a gauge read against whole limits (disk, progress) is whole | `31.0 %` and `61 %` are both read right, and a table column stays aligned | One rule for every percent |
| D-36 | Messages on the names page and in the documents are the session files of the terminal page, placed by the generator | One text for one message; the first audit found the same message written three ways | A hand-written copy on each page |
| D-37 | An alert's time is the time it fired, after the wait in its condition | It is the time the operator was told; the cause has its own time on the same page | The time the condition began |

## 14. Critique of the earlier material

### The provisional system "Viewfinder" (`design/style/`)

What is wrong:

- **It is a theme, not a design of the product.** Its idea ("a surveillance monitor that keeps a careful log") is carried by ornaments: viewfinder corners around a number, a blinking amber "recording light", stamps in uppercase mono. Remove them and nothing of the idea is left. None of them says anything about the data.
- **It decorates with meaning-bearing colour.** Amber is a brand colour, the "live" light and the warning colour at once. The disk at 61 % and a healthy live role use the same dot shape; only the hue differs.
- **It is a sample sheet.** Each surface is one small card: one event card with six rows and "+ 3 relays", one status card, five short terminal blocks. No page is designed whole. No surface is shown at 390 px. No empty, error or unknown state exists.
- **It hides the product's own truth.** The event id and the author are cut in the middle (`5c8e04b7f1…e2a91f03`). The provenance list stops at six of nine relays. "Not seen" and "unknown" do not appear anywhere, although the plan says that unknown is not zero.
- **Its charts change the data.** The daily line is smoothed. The provenance chart measures from "signing", which is a time the author wrote, not a time BigBrotr measured; points are coloured by network, so the method (live, req, neg), which is the proof, is not shown. The heat map has no cell for "not measured".
- **Cards everywhere.** Every example sits in a rounded card with a border on a warm ground, inside a fake browser frame. The frame is larger than the content.
- **Three typefaces without a reason from the product.** The display face is used only for headings; the mono is wide (a 64-character id does not fit a row); labels are all-caps mono with letter spacing, which is the hardest text to read on the page.
- **The terminal examples are not real sessions.** `writer` is shown as a role (there are four roles and it is not one). The status shows five lines of the real output. The error is good; it is the only message that follows a form. Nothing is checked against 80 columns, no ASCII form, no measured colours.
- **Nothing is designed below the surface.** No vocabulary, no command grammar, no API shape, no column names. The preview pages hold names, but nobody checked them against each other (the names page lists what that check found).
- **The mark was a trace.** The SVG was the outline of a 790 px bitmap: about 30 KB of small steps. Below 32 px the system dropped the ostrich and kept only the camera, so the favicon no longer showed the subject. The files in `design/brand/` are now built from the redraw.

What can stay: the subject of the mark and its violet; the practice of measuring text contrast in the build; self-hosted fonts with open licences; the rule that a state has a symbol and a word; the tags measured, estimate and mockup; the wish to stamp facts with source and time (kept here as the source line, without the theatre).

### Directions A, B and C (`design/study/` before this specimen)

- **All three are one layout with three skins.** The same cover, the same two cards, the same terminal block, the same choice box. Only the palette, the typefaces and the ornaments change. So they cannot be compared as designs: none of them makes a decision about the product.
- **A (Viewfinder, evolved)** keeps every defect above and adds more stamps.
- **B (Signal)** is the cleanest: a dark ground, few colours, mono numbers. But its idea is again theatre: a measuring grid behind everything, "CH1", scales with ticks under a number that has no scale, a second accent (cyan) with no meaning. Dark only: nothing for a document, a README or print. What is kept from it: the night ground of the bar and the terminal, the restraint in colour, numbers in mono.
- **C (Ledger)** has the right instinct that the product is a record, and it uses rules instead of boxes. But it dresses the record as an old book: a serif, catalogue numbers "No. 0001" on rows that have no number in the product, a state drawn as an inked stamp. What is kept from it: rules instead of boxes, and the idea of the record.
- **None shows a second page, a narrow screen, a state, a message, or a name.**

### What the quality reference does well

The reference is another project's design work that the owner named as the pass mark. In concrete terms it does these things, and this specimen follows the method, not the look:

- **One sentence of character decides everything.** Each rule can be traced back to it, and the spec says what the style refuses.
- **It measures.** Contrast is computed from the tokens on the page. The first data palette, chosen by eye, failed the measurement and was replaced; the page says so. Terminal lines are counted against 80 columns.
- **Colour has jobs.** The accent means one thing. A state colour never works alone. Data colours stay in data.
- **Every surface is a real thing with real content.** Whole transcripts with true-looking numbers, a whole landing page at desktop and phone width in both themes, each component with all its states, the same transcript in colour, without colour and in ASCII, generated from one source.
- **States are designed.** Empty, loading, error and "cut short" exist for everything that can have them. A truncated result says so in place.
- **Words are designed.** An error has a fixed form: what, why with the arithmetic, the ways forward as commands, and the state left. One word names one thing, and the decision is written down.
- **The mark is constructed.** Numbers on a grid, sizes with a marked minimum, a heavier cut for small sizes shown pixel by pixel, a row of wrong uses.
- **It is honest about itself.** It lists where the style strains, what the mockup fakes, and which questions are open, each with a recommended answer.
- **Decisions are recorded with reasons**, so that a later reader can tell a choice from an accident.

Where this specimen tries to go further: the state sign comes from the mark and is the same on the terminal, the web and the charts; unknown is a first-class state on every surface; each block names its source view and time; the names of CLI, API, SQL, configuration, metrics and code are one contract on one page, with every change listed.

## 15. Where the design strains, and what is not verified

Where the design strains:

- **A fresh event is mostly unknown.** The sample event is two minutes old: served on 6 relays, announced on 1, absent on 12, unknown on 2,085 of the 2,104 collected relays. This is the honest answer under rule D-23, and it is the first thing a new user sees on an event page. It may read as "the product knows little". The page says that the count falls as the history pass asks; a design for "how fast does unknown fall" does not exist yet.
- **Exact values in pages for people.** `not_asked` and `refused_size` with an underscore are correct and can be typed, but they are not prose.
- **The narrow mono.** Iosevka Fixed is 0.5 em wide. It makes ids fit, but long mono paragraphs (event content, a log) are tighter than in a usual terminal font.
- **The night bar on a light page** is a strong block. It is the only one, but on a short page it weighs a lot.
- **Three state colours on a soft ground** in the light theme are near the floor: `--ok` on `--well` is 5.1:1.
- **Dense pages on a phone.** At 390 px the relay page is long. Tables of text become lists; a matrix and the palette tables scroll inside their own box and say so.
- **The relay page is heavy**: about 139 KB of HTML, most of it the inline health chart.
- **The lens at small sizes.** The dotted form and the ring are close at 9 px on a low-density screen. The word is always beside it.
- **The data palette with "other".** Some of the 21 pairs are under the floor (the data page prints them per theme and vision type). They are never adjacent today; a new chart could break that. `--d1` on the page ground is 3.00:1: it passes the floor with no margin.
- **The names page is long**: about 46,000 px at 1400 px. It is a contract, so it is complete. A strip of its sections stays at the top of the window, and the eight groups of changes are folded.
- **The sample data.** Every figure is invented for one installation at one moment. Three audits found and fixed contradictions; some can remain, because the product pages are written by hand.

Open points of the product pages. Reviewers rated them "could": taste or polish, no wrong field and no defect at 390 or 1400 px. A web issue that builds the page decides each one:

- `index`, `home-*`: the hint under the box wraps at about 390 px under a 784 px field; the hatched parts of the coverage meter restart their hatch at each part.
- `home-demo`: a JSON address that wraps makes one source line two lines tall, so two source lines side by side stand at different heights.
- `home-monitor-only`: Coverage stays a live place in the bar while its page says "not collected"; the closing note repeats the block.
- `home-first-start`: the values of "What you asked for" start at another edge than the checklist above them.
- `status`, `status-fail`: blocks side by side have their own label width, so their values start at different edges; the commands in the Fix column of the alerts run inline.
- `status-fail`: the Maintain block leaves out the thresholds that `status` shows.
- `not-found`: the problem body has `"fix": []` while the page offers "Did you mean …".
- `go-relay-unknown` at 390 px: in the list form one rule cell keeps its last word on its own line.
- `api-docs`, `api-problems`: a section starts in three ways (hairline under the head, ink rule above, hairline); the footer of `api-problems` says "this page as JSON" for `/openapi.json`.
- `about`: the hairlines of the lists run the whole width under a text of 75 characters.
- `docs-article`: some lines end with one short word.
- `author`: the Activity count of 2026-12 (14) and the latest events barely fit; the outbox SQL is a pointer to the query of api.md, not the query.
- `author-gift-wrap`: no Activity block.
- `event-unknown`: no "in a terminal" line, where `event-absent` has one.
- `event-imported`: the Source column repeats `export:staging` that the block head already names.
- `events`: the Author column repeats the one author of the filter on every row.
- `events-too-broad`: one count in two forms ("1.9 G rows", "1,900,000,000 rows").
- `events-cursor-mismatch`: no link after the HTTP line, where other error pages have one.
- `event-not-found`, `author-not-found`: the field under the notice cuts the long key.
- Every page at 390 px: a long address in the footer can leave two characters on its last line.
- Provenance timeline at 320 to 390 px: when one relay name and its figures do not fit side by side, every row puts its figures under the name (three lines a row).
- `relays`: "Seen 30 d" mixes short forms ("31.4 M") and full counts ("410,204").
- `relay`, `relay-stale`: the source lines of the unequal pairs (8/4, 7/5) stand at different heights; only halves (6/6) align them.
- `relay`: "(v4 and v6)" is only part of the vantage that census.md writes ("v4 and v6 · g u0 · AS 24940"); the relay document has no vantage field (a spec gap).
- `relay` at 390 px: "sockets: live 1, history 0" can part a label from its value.
- `relay`: the Health chart carries an "In a terminal" line; other blocks put the command in the footer.
- `relay-refused`: the tested NIPs line lacks "what this installation saw work"; the health caption says "shares" over a table of counts; three relays fail on the same day 11-27.
- `relay-docs`: the table shows the sha256 cut to 4 + 4 characters.
- `map`: the CDN figure label "In this group" says little.
- `stats`: the "Complete to" column repeats the lede on every row; at 390 px "gift-wrap" can break at its hyphen.
- `stats-replication`, `stats-delay`: the order of the By kind rows is not explained, and the selected kind is not marked.
- `stats-delay` at 390 px: "the rest" stays on the events line where the other rows wrap.
- Forms of the statistics: legends write the parameter in brackets ("One row per (period)"), labels do not.
- Forms of the statistics: a hint under one field sets the height of the whole row, so Show starts 40 to 60 px under the last field (`stats-relay-reach`, `stats-zaps`, `stats-arrival-spread`).
- `stats-arrival-spread`: each row of a band chart joins two buckets of the table, so the chart is coarser than the table under it.
- `stats-no-holder-left`: one count in two forms ("15.1 M" in the figure, the exact count in the table).
- `relays-reach` at 1,100 to 1,400 px: an onion address takes four lines in the Relay column; a long host could be shortened in the middle, with the full address in the title (a spec gap).
- `stats-relay-reach`, `relay-reach`: the median columns do not repeat "30 d"; the window is in the title of the page and of the block.
- `rank-from`: the block "From another key" holds only the form and has no source line.
- `search`: "results 1 to 6" has no total, because the answer gives none (a spec gap).
- Every page: a JSON link is named "JSON" alone, so a list of the links of a page shows several links with one name; the bar's places, the filters and the pager say where they go only by their words.
- Every page: some facts are only in a `title` (the health rules, the judged hours of a share), which a touch screen and a keyboard do not show.
- Every page: a notice title is bold text, not a heading, so it is not in the outline.

What is not verified:

- No product code exists. Every command, answer, page and query is designed, not run. The SQL in source lines was never executed.
- Chromium is the engine of the design. The rendered checks also pass in Firefox, and Firefox and WebKit (the builds of the pinned package, on Linux) draw every page with no sideways scroll at five widths. Safari and the browsers of real devices are not tested; the charts place SVG parts with CSS `calc()`.
- Print rules exist; no page was printed. axe-core ran on every page in both schemes. A script walked the keyboard order and the visible focus, and read the pages at 200 % zoom, on one page of each template. No screen reader was used, and no person tested the keyboard order.
- Terminal colours are measured on the published default values of six themes, typed in by hand; faint is modelled as an even mix. No real terminal with wide "ambiguous" characters (some CJK setups) was tried.
- The small cuts of the mark are rasterised with cairo, not with a browser.
- The contrast figures use the WCAG 2 formula on flat colours. Text on the hatch always sits on a solid ground, so the hatch itself is not measured as a ground.
- The font files are subsets: Latin, digits, punctuation and the marks that the product prints. A character outside the set falls back to a system font.
- The product pages in `product/` are made by the templates of `tools/web.py`, except the three document pages (`docs-article.html`, `api-docs.html`, `api-problems.html`), which are written by hand.
- The names page follows the specification in `docs/spec/`. Where it shows a table that the specification owns (configuration keys, alerts, metrics, error types), the table is generated from the specification text.

## 16. Questions for the owner

The direction is approved. The questions below stay open until they are answered. Each open question has a recommended answer (★).

1. **The direction.** Answered: approved. The record, the lens as the state sign, the source line, one violet, rules instead of boxes.
2. **The mark.** Answered: the lens and the hood follow the original drawing. The state sign is the same lens seen from the front. Open: approve the new front of the camera and the crop of the favicon on the foundations page.
3. **The typefaces.** ★ Atkinson Hyperlegible Next and Iosevka Fixed. Or a wider mono (0.6 em): easier in long text, but a full event id no longer fits a table row or a phone.
4. **Values as stored.** Answered by the specification: `not_asked`, `refused_size` exactly, on every surface; a sentence for people may use plain words.
5. **Absence.** Answered by the specification: `absent` only with a history or audit session that ended `ok`, or a recorded removal; a fresh event is mostly `unknown`, with its reason.
6. **Relay life cycle.** Answered by the specification: two fields, `state` and `health`.
7. **Presets of `init`.** Answered by the specification: no presets. `init` asks four questions; one set of defaults.
8. **Exit codes.** ★ `4` for not found; a `doctor` warning exits `0`, and `--strict` makes it `3`.
9. **Theme.** ★ Follow the system, no switch, the bar always night. Or a switch in the bar (needs a cookie or a script).
10. **The full system.** Every route of the web interface is drawn from the templates; `web.html` has the catalogue.

The names page has 3 more open points that the specification leaves open; each has its recommendation there.

## 17. Files and checks

| Path | Content |
|---|---|
| `index.html` | The overview: the direction, the rules, one of everything |
| `foundations.html` | Identity, colour with measured contrast, type, the lens, space, components, words |
| `terminal.html` | The sessions of the `bigbrotr` command, each in three ways, and the rules |
| `web.html` | The pages of the web interface in real viewports, and the rules |
| `product/` | The pages of the web interface as real HTML documents |
| `data.html` | The chart forms, the measured palette, the rules |
| `docs.html`, `README.sample.md` | A documents page, the API reference and its error types as real pages; the README |
| `names.html` | The vocabulary and the grammar of CLI, API, SQL, configuration, metrics and code |
| `system/tokens.css` | Every value |
| `system/base.css`, `signs.css`, `charts.css`, `web.css`, `docs.css` | The product stylesheet in parts; `system/bigbrotr.css` is the one generated file |
| `system/signs.svg` | The drawn signs, made by `tools/signs.py` |
| `system/specimen.css` and the other `system/*.css` | Styles of the specimen pages only |
| `system/fonts/`, `system/mark/` | The fonts with their licences; the mark in every form |
| `screens/` | Screenshots of the pages, made by `tools/screens.py`, for `README.md` |
| `tools/` | The generators: `build.py` (contrast tables, the product stylesheet, the head and the bar of every page, the checks), `render.py` (the checks in a browser), `signs.py` (the signs), `fmt.py` (one form for a quantity, a time, an id, a relay address), `names.py` (the tables that two pages share), `mark.py` (the mark), `term.py` (the terminal sessions in three ways), `charts.py` (the charts as SVG), `web.py` and `routes/` (the templates and the product pages), `catalogue.py` (the route catalogue and the frames of `web.html`), `frames.py` and `screens.py` (the screenshots) |

Checks, from `design/`: `python3 study/tools/build.py --check` runs the checks of the specimen. It needs no setup: it gets its browser (Chromium, one pinned version) and its libraries on the first run. Where the address space of a process is bounded (`tools/gate full` on the development host) Chromium cannot start, and the Firefox of the same pinned package draws the pages for the same checks; the run says which engine it used.

The checks on the files fail when: a text pair is below 4.5:1 or a line or data mark below 3:1; a stylesheet or a page holds a colour literal outside `tokens.css`; a font size or a line height in a stylesheet is not a token; a terminal line is longer than 80 columns (JSON and tab-separated rows are never cut); a terminal picture has no session file; a page does not hold the current transcripts, charts or signs; a page has no title, no icon, no viewport or no language; a sign is not on its 12-unit grid or is not in the drawn set; a local link is broken; a generated file is stale; a page, a stylesheet or a session holds a word of the list of dropped words (`python`, `corpus`, `legacy`; the list of exceptions is empty).

The checks in the browser draw every page, light and dark, and fail when: a page scrolls sideways at any width from 320 to 1440 px, or a box that scrolls does not say so; a text line in the text face is longer than 75 characters, the words of a table cell included (`.tbl td.w > .say`); a line starts with the dot that parts two things (at 320 px also); a page scrolls sideways with every disclosure open; a column cannot be seen whole beside a first column that stays; a font size is off the scale or under 12 px; a line height is not whole pixels or is smaller than its text; a character is not in the shipped fonts; a date, a time or a grouped number is in the text face, or a unit is in mono; a word is in a state colour; a sign is not a whole multiple of 12 px, does not match the state beside it, or is under 3:1 on the ground it stands on; a text is under 4.5:1 on the ground it stands on; a sign is gone on paper (grounds removed); a sign is gone in forced colours.

An element leaves one of these checks only with `data-check-skip` and the name of the check (a wrong example shown on purpose, the values of another product such as a stock terminal theme or GitHub; `boxes` for a code block drawn as GitHub draws it, with no "scrolls sideways" words; `dots` for a line that may start with a dot). `build.py` prints how many do.
