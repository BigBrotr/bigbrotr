# Subject 7: Pages and terminal

GitHub: #3068, #2749, #2926. What the questions are: `subject-5-questions.md`. What the documents hold: `subject-6.md`.

## 1. What a person has when it is done

A person opens the site and reads in seven sentences what this archive knows. Each sentence leads to a page that reads from top to bottom: the answer, a picture, the rows. Every relay, event, author and kind has one page and one name. The terminal says the same facts in the same words. Where a number is missing, the page says why, and when it can be there. It reads well on a phone, in the dark, without scripts. What a stranger wrote never moves the page and never speaks for us.

## 2. Promises

| # | Promise | Kind |
|---|---|---|
| 1 | Page and terminal say the same: the same facts, words and numbers | promise |
| 2 | A missing value is a word with its reason; never 0, a dash alone, or an empty chart | promise |
| 3 | No page fails as a whole because one part failed | promise |
| 4 | The text of a stranger is text: escaped, cut at one length, whole on its own page. A link in it is not followed or opened by us | promise |
| 5 | The secret address of a relay is seen only with the right `operate`, on every page, in every document, log and file | promise |
| 6 | A secret key that was pasted is not repeated, stored or put into an address | promise |
| 7 | The command, the JSON and the citation on a page give the numbers of that page | promise |
| 8 | No page is wider than the screen from 320 px on; contrast holds in light and dark; no script is needed to read | promise |
| 9 | Every page can be reached from the menu or from the thing that it shows | promise |
| 10 | The seven subjects, home, relays, events, authors, kinds, coverage, ranking, comparison, status, about | feature |

## 3. The form

### 3.1 One sheet, two drawers

`SHARED.md` has the ground: `Sheet`, `Part`, `Fact`, `Fault`, `Repair`, `Stranger`, `num`, and the two drawers. This subject fills them. New here: `Known`, `Why`, `Cell`, `RelayName`, `Picture`, `Place` and `words`; each gets its line there before it is written.

| Type | Is | In |
|---|---|---|
| `Known<T>` | `Is(T)` or `Not(Why)`. In JSON: `null`, and its entry in `left_out` | `core/doc/known.rs` |
| `Why` | one list of 13 causes, each with its facts (the day on which a number comes, the role that is off). Each has one of five groups for the eye: not yet; not kept here; private or off; ask for less, or failed; not known | same |
| `Cell` | one value of one kind: count with its noun, share with its base, time, day, span, bytes, kind, relay, author, event, word of a closed list, text of a stranger, a `Not`. It holds no markup | `core/sheet/cell.rs` |
| `RelayName` | the name of a relay. It can be drawn only for a `Reader`; for others the secret part is "…" | `core/sheet/relay_name.rs` |
| `Stranger` | a text of a stranger. Our own words are `&'static str`. Neither fits in the place of the other | `core/stranger.rs` |
| `Sheet` | title, what it says first, facts, parts, `left_out`, its day; here also: how it is counted, where to go on | `core/sheet.rs` |
| `Part` | a name with facts, a table, a picture or a text | same |
| `Table` | columns (head, one sentence what it means), rows, order, how many more | `core/sheet/table.rs` |
| `Picture` | one of five forms, unit, period, base, rows. Without these it does not compile | `core/sheet/picture.rs` |
| `Place` | a page: name, address, who may open it. Every link is a `Place` or a `Cell` | `core/sheet/place.rs` |

`sheet(&Document) -> Sheet` is a pure function, one file for each thing in `core/sheet/`. Two drawers know no document: `serve/src/page.rs` with one template, and `bigbrotr/src/text.rs`. Both take a `Sheet`, the `Reader`, and a width. The JSON is the document itself.
A question draws itself: from a `Question` and its answer comes a `Sheet` by one function, in two forms: **rows over time** and **ranked list**. No question has a page of its own code, unless the stop rule of subject 5 holds.

**What the table does for all:** rows with an answer come first; a word that is the same in all rows goes to the head; equal empty periods are one row; newest first; numbers right, with one form in one table; a state does not wrap; a table is as wide as its content; on a phone a row is a small block. Under it one line: "50 more: next".
**A word has one meaning.** All words of states and headings stand in one list, `core/sheet/words.rs`. Not used: budget, cut, insert day, low coverage, saturated, level full, epoch, `neg`, `req`.

### 3.2 The frame of a page

From top to bottom: menu and box; title; one line of freshness ("Numbers complete to 29 December. This site has collected since 27 December."); the answer in one sentence; what can be changed; picture; table; other parts; "How it is counted" (the sentences of the question and one link to the methods); "Cite" (one line with the day, the JSON, the command).
Menu: Relays, Events, Kinds, Statistics, Coverage, Ranking, About. An operator also sees Status.
A refusal is the same page with the form open, the wrong field marked, the allowed values in the words of the page, and a link without it. A command for the host is shown only to an operator.
Fixed limits: 25 rows in a list, 24 periods in a table over time, 10 rows in a part, 65 letters of a stranger's text in a cell, 2,000 in the page of an event. Nothing counts bytes.
Every page is `no-store` when a part is missing; else 60 s.

### 3.3 The pages

| Address | Content |
|---|---|
| `/` | Seven sentences, one for each subject: the first question of its page with its number and change. The box. On the first days a sentence says when its number comes |
| `/subjects/<name>` | seven pages; their questions in the order of `subject-5-questions.md`, each with sentence, picture, five rows, link |
| `/stats`, `/stats/<question>` | the list of all questions under the seven subjects: question, number or name, change. One question with all its choices |
| `/relays` | one table: name, state, answers in 30 days, opens in, events, only here, reads back to, software, country, named by. Filters; ready choices are links. The facts of a list come from the ready row `relay_now` (subject 4) |
| `/relays/{relay}` | the sheet of a relay: what it is, does it answer, what we read of it, what it has, what it lost, its document. Below: sessions, checks, documents as plain tables. An alert is a sentence: "It changed its description on 31 December." |
| `/compare?r=a&r=b` | two to four sheets side by side, rows in one order; first row: which opens faster and how many events both have. One that cannot be read is a column of words |
| `/events` | filter form, 25 rows, "next", a link "count them". The column Content says what the kind says: name of a profile, number of entries of a list, sign of a reaction, amount of a zap |
| `/events/{id}` | the sheet of an event: kind, author, content, marks, where it is. One list of relays, with the author's write relays marked, and "after the request" beside a relay that was asked to delete |
| `/authors/{key}` | profile, what they wrote by kind and month, one table of relays (named, has events of theirs, last seen), followers and follows, zaps received, outbox check behind a link |
| `/kinds`, `/kinds/{n}` | the question by kind; one line what the kind is; the questions with `kind=` |
| `/coverage` | strip of months for all; for each relay one cell a month: full, part, none; most events first |
| `/rank` | the ranked list, whose seeds, which day; with `from=`, the ranking from one key (6.23) |
| `/map` | leads to the question `relays` by country |
| `/about` | the document meta as a sheet; what the archive cannot say; how to be left out; how to cite; removals |
| `/status` | operator. The list of facts of subject 9 and four charts (events an hour, delay, disk, memory; day and month) |
| `/login`, `/logout` | a token goes into a cookie (`HttpOnly`, `SameSite=Strict`, `Secure` behind TLS). The page after it is one of ours |
| `/docs` | openapi.json, the list of methods (every question's `how`), the list of errors. No viewer |
| `/robots.txt`, `/sitemap.xml`, preview tags | public installations only |

The box takes everything of `/v1/resolve`. A pasted secret key gets a warning page that does not hold it. The preview of a page of an author or event holds no text of a stranger, only our words.
Gone: the page of the configuration (status says "open to everybody: yes"), the log of headlines, the four pages of tabs, the reference viewer.

### 3.4 Pictures

Five forms: **columns**, **lines** (at most 4), **bars** (ranked, full width is 100 % for a share), **strip of days**, **timeline** of one event. The server writes the SVG once with places in percent, and a `<title>` on each mark. The newest value stands beside the picture, the table is under it.
Rules, held by `picture.rs`: a missing period is a gap with its word, never a bar; a month still collected is an outline; an axis of a count begins at 0; over 60 periods it is a line; under 2 periods or with no number there is no picture but a sentence; a sampled point says which one of its period it is ("the highest minute"). Colours: one for one idea, from the tokens. Before changing one, use the list in `design/system`.

### 3.5 The terminal

A sheet at 80 columns, or the width of the terminal up to 120. Closed parts come with `-v`. Two forms of a size (1.2 M, or all digits with `--exact`). No ASCII form of signs. Not a terminal: plain, without colour. Commands that read: `event`, `author`, `relay`, `relay list`, `query`, `stats`, `coverage`, `rank` (with `--from <npub>`), `kinds`, `status`, `meta`. `relay check` keeps its own text. `--json` gives the document as it is.

### 3.6 Design system

`design/system/`: `bigbrotr.css` (one file by hand, with the tokens on top), fonts, `signs.svg`, logo files. `design/README.md`: the rules of a page on one screen. The product draws one page `/design` in a development build with every part in every state, from example documents in `core/tests/documents/`. Example names are `relay.example.com` and made keys, never real ones.
A rule of the stylesheet that no page uses goes at the end.

### 3.7 What was refused

| Refused | Why |
|---|---|
| A text for the terminal beside the page | for one event the page said "on 3 of 4 write relays", the terminal 4 |
| Drafts of pages in Python, charts drawn a second time | 138 drafts were measured, the product was not |
| A limit of 100 KB that counts bytes | fixed rows and letters give the same |
| Weeks, 11 forms of charts, notes with an "i" | nobody asked |
| A chart library | five forms are about 900 lines and need no script |
| Reading the terminal text back for `/status` | the page looked for words such as "try" |

### 3.8 Trial T11, beside the writing

*Who:* the author of this subject, with the sheets of the event and of the relay, which come first in the contribution. Start from the paper sheet at the end of #3068.
*Steps:* write both sheets, the frame and both drawers. Count lines without tests. Give ten example documents of each in the terminal to a reader who did not write it: can the reader say where the event is, what is missing and why?
*It holds when* a sheet has at most 300 lines, frame and both drawers together at most 2,500, no drawer names a document, and the reader answers eight of ten.
*Else:* the sheet stays for the page. The terminal gets texts of its own from the same `Known`, `Cell` and `words.rs`. Only `bigbrotr/src/text.rs` changes, and a folder of texts comes beside it.

## 4. Moved, written again, left

**Moved as it is:** `design/study/system/*.css` joined into one file (`tokens`, `base`, `bigbrotr`, `charts`, `web`), `fonts/`, `signs.svg`, `design/brand/{png,svg}`; `serve/src/web/{country,assets,crawl,avatar}.rs`; the number and time forms of `web/fmt.rs` and `render/form.rs`, one of each; the arithmetic of `web/chart/{axis,timeline,columns,lines,ranked}.rs`; the cutting and escaping of `render/inert.rs` and the texts of `hostile_content_is_inert`; the words of `core/src/doc/{presence,hidden,relay_facts}.rs`; `render.py` (browser check) with the product's addresses; the login rules of `web/login.rs`.
**Written again:** sheets, frame, both drawers, home, subjects, lists. Read first: `web/event.rs`, `web/relay_page.rs`, `web/author.rs`, `render/event.rs`, `render/relay.rs`: they hold the cases.
**Left:** `serve/src/web/question/` (all), `web/{relay_tabs,map,config,reference,movement,once,go_on,state,blocks,html}.rs`, `web/chart/{bands,cumulative,meter,matrix,spread,stacked,multiples,hit,spark,strips,health}.rs`, 58 of 60 templates, `render/stats*`, `render/golden_texts.rs`, `render/read_texts.rs`, `design/study/{product,screens,tools}` and its HTML, `docs/spec/web.md` (its promises stand here in 2). #3068 counts 34,569 lines before and 11,000 after (estimate).

## 5. Items

| Ids | Group |
|---|---|
| 7.1, 7.2, 7.3, 7.5, 7.38, 7.50 | design system, no drafts, one page of promises |
| 7.6, 7.7, 7.8, 7.9, 7.10, 7.11, 7.33 | frame, values, words |
| 7.12, 7.13, 7.14, 7.15, 7.19, 7.20 | docs, preview, login, box, about |
| 7.16, 7.31, 7.32, 7.34, N.12 | home, list of questions, freshness |
| 7.17, 7.18 | status |
| 2.48, 7.21, 7.22, 7.23, 7.24, 7.25, 7.26 | relays, coverage |
| 6.19, 6.21, 7.27, 7.28, 7.29, 7.30, 7.35, 7.36 | event, events, author, kinds, ranking |
| 7.37, 7.39 | pictures |
| 7.40, 7.44 | terminal |
| 5.38, 7.45, 7.48 | texts of strangers, secret addresses |
| N.3, N.4, N.5, N.6, N.7, N.8, N.9, N.10, N.11, N.29 | new questions (their counts: subject 5) |

## 6. Faults that must stay impossible

| Fault | Excluded by |
|---|---|
| 0 where nobody asked (#3068, 34; `/map`) | `Known` has no number to print |
| Page and terminal disagree about write relays | one sheet |
| A hash or a long name wider than the screen (#2749) | cells that may break, `Stranger`, the browser check on the product |
| A cite line without `by=` gave other numbers (#2749) | the command is made from the same parameters; tested for every question and parameter |
| A chart kept the oldest months | documents give the newest first |
| "Pasted key was not stored" beside "words are kept 14 days" (#2749) | the box refuses before anything is written |
| A list of relays with "not asked" beside a full band | both read `coverage` once |
| A word of the inside on a page | `words.rs`; nobody else can write a state |
| Hidden characters of a stranger in the terminal (#2156) | `Stranger` |
| A relay's secret path in a new document | `RelayName` needs a `Reader` |

## 7. Order of work

Two contributions, written at the same time as subjects 5 and 6, in `serve/src/page/`, `core/sheet/`, `bigbrotr/` and `design/`, on example documents in the forms of those pages. Nobody waits for real numbers.
1. **Types, frame, both drawers, the five pictures, design system; event, relay, comparison, author, kind; events, relays, coverage, ranking.** T11 begins with its first two sheets. **Two readers for `Stranger`, `RelayName`, `Reader` and the login.**
2. **Questions in two forms, seven subjects, `/stats`, home, about, status, docs, box.**

*Proof for each:* every example document with each field that can be missing set to each `Why`, drawn both ways: the word is there, no number in its place, every known value is there (values only, no engine). Pictures by numbers worked out by hand. Texts of attackers. Then, once, all addresses on the filled test record as visitor and operator, in the five states, looked at by the browser check: 320 to 1,440 px, light and dark, every fold open.

## 8. Done when

- Every address answers on the test record in all states and on `next-live`; no link leads to a page that its reader may not open.
- Once, when all is there: for 50 relays, 50 events, 50 authors and each question, a script reads the numbers of the page, the terminal and the JSON: they are equal. The facts that the old page had and the new one lacks are on one list, each with its row of final.tsv.
- Three people or readers who do not know the product read the seven pages and say what they learned. A picture from which nobody learned anything goes. They do the ten tasks of #2749; what stops them is repaired.
- The lead looked at every page on real data, on a phone too.
