# The model part: a question as data, its lines now and then

By a0b5, 31 December, for the lead and for a reader who has never seen the model. **To decide: does a question become one list of data, as in the trial?** The trial is real code, not text: `/work/scratch/3102/form1` (the arrival spread alone), `/work/scratch/3102/form2` (with the question that fits least); both are in the branch `3102-form` under `trial/`. Read `form2/src/arrival_spread.rs` first, then `selective_absence.rs`, then `column.rs`. The branch `3102-count` itself has still the first form.

Counted with `/work/scratch/3102/lines.py` (dev `2346d02da2`; `-v` names every file) and `git diff --numstat`. A line is a line of the file; tests, texts and the test world (#3098) are in no number.

## The form

Now a question says four times what its row is: the columns of the table, a type for the document, a trait with functions for the head, the cell, the month and the picture, and a sentence as code. In the trial it is **one list of columns** (name, head, what it holds, what it means), and names of these columns in the sentence, in the months and in the picture. The type in the engine, the schema of the document, the file, the list of the page and of the terminal and the cells come from the list. The page keeps the list (the lead, 31 December), because the questions with a row for each relay need it: its rows are these columns, for every question.

**The question that fits least: `selective-absence`.** Its answer today is two lists in one, with a share of a sum of two numbers, nulls that depend on another column, two thresholds of the reader, and what the relay states of itself, read at the time of the request. In the trial:

- **It is two questions**, the relays and the authors: two honest shapes, with one count and its texts in one file. Who wants both asks twice; the page of one leads to the other.
- The common code grows by 72 lines: what a column can hold gets four words (a relay, an author, a share, and `Known(what, why)`: this or null, for this reason), the picture and the months one more form each, a request two more words (a relay, a share).
- **No flag, no function in the list, no option on a column.** `Known` stands around another word as `Option` around a type. One thing is near an option: the list of the authors has no months and no picture, so both have the word `None`.
- **What it loses**: the limits that the relay states now. An answer with the same name must give the same numbers, and this one is read later than they are. Its place is the page of the relay, which the row leads to, or a column of the count: then a number of November stands beside the limit of November. That is a choice of the product for part 3.
- **Not shown by the trial**: its count in two steps, and the page of it (about 110 lines more: relays and authors as cells, a chart over time, the numbers of one thing by month, two parameters).

## What the type of the row held until now, and what holds it then

| What must not happen | Now | Then |
|---|---|---|
| A cell, the sentence or the picture asks for a column that is not there | The compiler, for the field of the type. Not that the statement gives that field: only a run on an engine says it | One test over all lists, no engine, 0.0 s. Without it the page would have no sentence or no picture: this is weaker than the compiler |
| The statement gives another column, or another type, than the document says | Nothing: the rows go out as the engine gives them, and a column too many is seen by no test | One test over all lists: `DESCRIBE` of each statement is the list, names and types. Tried on a real engine: three of three, 0.2 s |
| A number is shown as a share, or the other way | The compiler, where the types differ (`u64`, `f64`); nothing between two `u64` | One word for each column gives the type in the engine, the schema and the cell, so it cannot be a share here and a number there. A wrong word is red in the `DESCRIBE` test |
| Milliseconds are taken for seconds | Nothing | Nothing: the name and the review |
| A null is read as 0 | An error at run time; for an `Option` the author of the cell decides, and can write `unwrap_or(0)` | A null is an error with the name of the column. In a column that is `Known(what, why)` it is a cell without a number, with its reason, and the compiler asks for it in each place that draws a cell |

A check in the compiler itself (a `const fn` that compares the names) would be about 35 lines of product code for what the test of 0.0 s holds. Not taken.

## The lines: one table

**Today against dev: about 3,960 more and 1,360 less.** Of the new ones only 160 are the question. The others are one frame for all questions, whose old twin stands until part 3, and three bridges (303 lines; rows of #2640).

"Gone now" is out with this pull request. "Gone with part 3": the new file does that work already for one question, the old one for the other 17, so it stands twice until then.

| New file | Lines | In the form of the trial | Gone now | Gone with part 3 (lines of today) |
|---|---|---|---|---|
| core `questions/arrival_spread.rs` | 160 | **110** | `doc/stats/arrival_spread.rs` 241, two SQL files 38, `views.sql` 19 | nothing |
| core `questions.rs`, `questions/row.rs` | 229 | **282**, with the least fit **354** | with the line above | `doc/stats/{meaning,mod,index}.rs` 872 |
| core `questions/asked.rs` | 305 | 305, with it about 335 | | `query/stats/{ask,cursor,place}.rs` 885, `web/question/own.rs` 393 |
| core `questions/live_arrival.rs` | 60 | 60 | | the same rule in seven SQL files of the jobs, each in its own words |
| core `doc/answer.rs` | 132 | 132 | | `doc/cut.rs` 509, 17 documents 2,192 |
| query `question.rs` | 451 | 451 | `stats/arrival_spread.rs` 159 | `stats/{frame,index,first_month}.rs`, `stats.rs` 1,637, 17 questions 5,120 |
| serve `web/answer.rs`, `answer.html` | 660 | 660, with it about 770 | `web/question/arrival_spread.rs` 503, of `kinds.rs` 15 | the other frame of the pages 2,750, 16 pages 8,201 |
| serve `http/api/question.rs` | 125 | 125 | of `api/stats.rs` 28 | `api/stats.rs` 505 |
| bigbrotr `question.rs` | 175 | 175 | of `cli/read.rs` 16 | `StatsCmd` and `stats` 1,018 |
| bigbrotr `render/stats/question.rs` | 90 | 90 | of `analytics.rs` 83 | `render/stats*` 2,663 |
| jobs `count.rs` | 391 | 391 | `day/step.rs` 19 | the runner 8,479, sums, slices, moves and working tables in SQL 1,223 |
| store `counted.rs` | 383 | 383 | | the marks of `derived_state`, inside the runner |
| Bridges A `jobs/stats/counts.rs`, B `query/stats/new.rs`, C `query/stats/door.rs` | 303 | 303 | | themselves |

**Files that take the place of nothing.** `live_arrival.rs` says once what a live arrival is. `counted.rs` has no single twin: what counts is spread today over marks, two swaps of tables and the rows of three jobs. Both stay as they are in the trial.

### One question

| | Today on dev | First form (the branch) | Trial |
|---|---|---|---|
| The arrival spread, with its count | 979, and 142 in files of all questions | 160 | 110 |
| Selective absence: document, read and page | 1,172, and its part of the texts | about 265 (guess) | 164, two questions; its count comes to it, 80 lines of SQL today |

Lines of a question that hold its words and its statements are nearly all of the 110: what is left has no code of its own.

### All of them, after part 3

19 questions: the 18 of today that move, and the authors of selective absence.

| | Today on dev | After, first form | After, trial | How sure |
|---|---|---|---|---|
| The frame: the new files without the bridges | 19,711 | 3,001 | 3,054 | counted |
| What the arrival spread does not need and others do: relays, authors, shares, days and weeks, a comparison, more pictures, coverage beside a number | in it | 1,500 to 2,500 | the same | a guess; the least fit alone needs about 210 |
| Another way to count (a period in the place of another), what is counted again, what a removal leaves | in it | 600 to 1,000 | the same | a guess, by the pages of a3ae |
| 19 questions | 15,513 | 3,000 to 4,900 | 2,000 to 3,500 | 110 for a simple one, about 200 for one with two parts |
| The one statement of each table, with its columns | 959 | 1,300 | 1,300 | the statements stay |
| Statements for sums, slices, moves, working tables | 1,223 | 0 | 0 | |
| Views of the record beside `live_arrival` | in the statements | 300 | 300 | a guess: five of 60 lines |
| **Sum** | **37,400** | 9,700 to 13,000 | **8,800 to 11,700** | |

So the sum is not larger than today: a quarter to a third of it. If every guess is wrong by a factor of two it is 19,000, half of today. Not in the sum, on both sides: 7,893 lines that do other work and are written again by their own part (the index, the pages of the kinds, the headline numbers, coverage, the lists of authors, health, the ranking).

## What else could be smaller

- **The months of one kind** are a table beside the list: 60 lines of `answer.rs`. The list of one kind, sorted by month, says the same in 72 rows in place of 12. Kept: a trend is read in 12 rows and not in 72.
- **Bridge C** could go now (93 lines): the new read would then know the old frame in many places, and part 3 would have to find them.

## The proof with a real record

The old count and the new one on the same rows: `/work/scratch/staging-3102-numbers.sql`, seven statements that only read.

| Record | Rows that differ | Events old, new | Took |
|---|---|---|---|
| Staging, one hour (statement 1, run by the lead on 31 December) | 0 of 491 | 13,461, 13,461 | 0.8 s, 71 MB |
| Staging, two days, the way of a count of all and of one day, and the cost of each side (2 to 7) | not run yet: the lead, from 10:40 UTC | | |
| My engine, 9.5 million live arrivals of 29 and 30 December | 0 of 2,844 | 1,375,393, 1,375,393 | 4.3 s, 526 MB for both |

On my engine the old one alone takes 3.7 s of CPU and 306 MB, the new one 3.9 s and 288 MB. What the page costs before and after cannot be asked on staging before 5 January, when the first event counts; on 6.3 million made rows of three years it is 38 ms before and 56 ms after.
