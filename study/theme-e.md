# Theme (e): asking

How people and programs ask the archive: command, HTTP API, relay interface, SQL, pages, statistics.

Read at `b09c0d1881`, 31 December. I built, ran and measured nothing. Each number has its source beside it. "Estimate" is a reader's or mine. "Not known" means that no source has it. A number after DECISIONS is the line of that file. An item such as 6.3 is a row of `items-6.tsv`.

## The answer in short

1. **Nearly every part here has a good reason. The cost comes from saying the same thing many times.** A statistic is written up to three times in SQL (2.42) and wired up to three times as a route, a command and a form (6.27). Its page is written by hand, 17 times (7.34). An event is told twice, for the page and for the terminal, and the two tellings differ (#3068). So the large gain is "say it once", not "say less".
2. **One description for each question and one sheet for each thing.** This is the most certain proposal: it takes almost nothing from a reader. The readers estimate about 7,000 lines for the questions, and more for the sheets (section 3, A and B).
3. **The new way to read lists is not ready.** Items 6.3 and 6.4 say "the engine refuses by itself, so no estimate is needed" and count about 1,190 lines as won. The test of that idea on staging failed (#2947, comment 6). The other idea, fixed rules by shape, is close to what the product had before #2672, and that broke. I propose a third form and a trial. Until then I count nothing as won.
4. **The archive counts much that nobody sees:** apps, bridges, hashtags, media hosts, replies against posts, hours of the week, who came and who left, how many relays one needs. But most of it **must not be shown as it is**. Of the "authors" of October, 97% signed a relay list and 0.6% wrote a note. The table needs one more bit first (section 4).
5. **The lead's rule "known keys first" does not work on a default installation.** Known keys come from the ranking, and the ranking is off until a person names seeds. I propose a second sign that needs no seeds (section 4).
6. **Three things that others want to drop earn their place in my view:** the comparison of relays, the three-way answer of the outbox check, and private messages for the person who proves the key (section 5).

## 1. Every place that answers a question

Lines are those of the items: product code, without tests. "Reader" is the verdict of the person who read that area. "Mine" is this theme. In "Still true": **yes**; **excluded** = another part prevents it now; **not worth it** = true, but too dear for this product; **never shown** = nobody has seen it happen.

### Reading the record: lists, counts, one event

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 6.1 one query core | 2,807 | One question gets the same answer by every door (#2745) | yes | simpler | **leave** the promise; simpler inside (Account, Selection, Page of #2947) |
| 6.3 estimate before each read | 891 | With a fixed list, 500 authors and one tag in one year read 3.98 M rows and 1.9 GB; a relay with a kind gave no page in 12 s (#2672, measured) | yes | other way | **trial first** (section 3, C) |
| 6.4 slices of time | 568 | A quiet filter read its whole range (#2317, DECISIONS 112) | yes | other way | **trial first**, with 6.3 |
| 6.5 budget and refusal | 504 | "One hostile query must not stop the writer" (DECISIONS 260) | the limits: yes. Nine causes and the found `since`: not worth it | simpler | **simpler**: two causes, one text each |
| 6.6, 2.36 "not found" only when proven | 342 + 228 | An index in rebuild gives no row, and that proves nothing (DECISIONS 109). One late insert made each search say "index incomplete" (staging) | yes | simpler / other way | **join** both in one flag, read once for a request |
| 6.7 pages with a cursor | 351 | A program must get each event once | yes. The hash of the filter: never shown | simpler | **simpler** |
| 6.8 follow by arrival (HTTP) | 611 | A client that follows must skip nothing, also not what history finds later (DECISIONS 111) | yes | ask | **join** with 6.9 (D) |
| 6.9 live tail of the relay | 1,016 | NIP-01 promises new events to an open subscription | yes | simpler | **join** with 6.8 |
| 6.10 exact count | 753 | A plain count was wrong: 15 minutes after a replay, 74% of the doubles were still there (DECISIONS 70) | yes | simpler | **leave**; followers from the follow lists |
| 6.11 days made exact with the last hours | 110 | The total should hold the newest event | not worth it: the number is old a second later | go | **go**; the number names its day |
| 6.12 number beside a page | 297 | One answer with rows and total | not worth it: a second statement for each search | go | **go**; the total is a question of its own |
| 6.13 kept answers | 359 | "Work that comes back costs what is new" (#2860). First rows of the questions: 371 to 441 ms; coverage of a month: 605 to 717 ms (#3068, comment 6) | yes, until ready rows exist | other way | **go later**, after E and a new measure |
| 6.17 marks: deleted, vanished, expired, replaced | 748 | Marked events are shown to all, so each must say its mark (DECISIONS 256) | yes. Three copies of the rule: no | simpler | **join** in one function |
| 6.18 relays of one event, with proof | 649 | What no other archive has: seen, announced, absent, not known (DECISIONS 80, 81) | yes | keep | **leave** |
| 6.19 page of an author | 1,137 | The largest author took 10 s (#3097), now 1.7 to 2.6 s (#2947) | yes | simpler | **simpler**: a part that does not fit is empty with its word |
| 6.20 outbox check | 500 | "Expected on a relay" must not blame a relay that was not asked (DECISIONS 80) | yes | simpler | **simpler, but not as proposed** (section 5) |
| 6.21 relays after a deletion request | 376 | What relays did after the request | written a second time beside the statistics | go | **go**: the event page has both times; add the words "after the request" |
| 2.48 pages of event and relay in the store | 6,753 | The census judges a round, and the page judges it again from 7 days of checks | no: one judge is enough | simpler | **join** (E) |
| 6.24 relays | 388 | Lists of relays took 3 to 4 s (#3097) | yes | keep | **simpler**: one ready row for each relay (E) |
| 6.36, 2.35 hidden kinds | 140 | The size of a read must not tell that a hidden event exists (DECISIONS 68) | in theory; never shown | ask | **leave until C is decided**: it needs this (section 6) |
| 6.44 own signed events beside the record | 693 | Own events are never rows of the record, because no relay gave them (DECISIONS 244) | yes for the rule. The merge with network copies: not worth it | other way | **simpler**: a filter that names our key is answered from the own events alone |
| 6.45 search for words | 379 | Optional, on by default, stopped by a guard on memory (DECISIONS 48, 49) | yes | ask | **leave** (section 5) |

### Doors: who may ask, and how much

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 6.32, 7.14 private and public, tokens | 380 + 841 | The network address proves nothing (DECISIONS 36) | yes | keep / simpler | **leave** the two modes; a quota for each token goes |
| 6.33 fair turns | 453 | One visitor must not make another one wait | yes; on a public site only | simpler | **simpler**: one rule for places, seats and memory |
| 6.34 rows for each minute | 258 | A stranger who reads all the time | excluded by the turns; already decided in #2947 | go | **go** |
| 6.35 the door | 495 | Half requests held the door of serve (#3130) | yes | simpler | **simpler**, but the two deadlines stay |
| 6.37 own private messages by NIP-42 | 327 | Decided with the hidden kinds (DECISIONS 257, 258) | yes | ask | **leave** (section 5) |
| 6.38 what each answer carries | 836 | A browser got 180,098 bytes in place of 41,558 (DECISIONS 292) | compression: yes. A hash of each answer: not worth it | simpler | **simpler** |
| 6.42 the archive is a relay | 1,802 | The only door that needs no new code in a client | yes | keep | **leave** |
| 6.43 NIP-77 as server | 420 | A copy finds what it lacks, 40 B for each record (DECISIONS 50) | yes | ask | **simpler**: a fixed number of sessions, no shared pool |

### Statistics

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 6.27, 9.30 the questions as routes and commands | 1,095 + 2,127 | Each door grew by itself | no reason for the second wiring | other way / simpler | **join** (A) |
| 7.33, 7.34 skeleton and 17 pages | 2,428 + 7,763 | The skeleton came to give one order to all (#3089) | the skeleton: yes. The 17 copies: no | simpler | **join** (A) |
| 7.31, 4.43 list of questions, first number of each | 929 + 1,413 | The start page would ask 19 questions at once | yes | simpler | **simpler**: one table (question, day, number) |
| 7.32 page of the headline log | 513 | An old month grows while history comes in, and a reader must know (DECISIONS 140) | yes, but as a sentence and not a page | go | **go**; "first shown as" beside a number that moved |
| 6.14, 4.14 cite, and read an older day | 389 + 2,040 | A cited number must be found again (DECISIONS 114). Nine of 19 questions refuse an older day (4.14) | the day of the answer: yes. The older day: never used | simpler / ask | **simpler**: day, source, version. The older day is the owner's choice |
| 6.15, 4.31, 7.26 how complete the history is | 1,055 + 498 + 1,478 | "0 events" and "not asked" are two things. The stranger read growth where there was none (#2749, comment 32) | yes, very | simpler | **join** in one row for each month (E) |
| 6.16 what an answer leaves out | 712 | A 0 would read as a measurement (DECISIONS 47) | yes | simpler | **join** in one list `left_out` |
| 6.22, 7.35 list by rank | 596 + 504 | A page never mixes two rankings (DECISIONS 125) | yes | simpler | **simpler**: the last run alone |
| 6.23, 7.36 rank from any key | 326 + 254 | A view that is not the operator's (DECISIONS 124); 0.39 s | true, not worth it: a sixteenth of the memory for a graph study | ask | **go**, if the owner agrees |
| 4.21, 4.23 on how many relays, hosts, countries | 304 + 427 | "Is Nostr replicated?" | yes | simpler / keep | **join** on one page |
| 4.22 which relays hold the same | 708 | Two relays can be copies of each other | yes. 117,069 of 310,876 pairs share under 10 events (#3063, comment 9) | simpler | **simpler**: only pairs with 10 or more, asked from one relay |
| 4.33 delay, spread, first relay | 604 | How fast is Nostr? | yes, for months in which we listened | simpler | **join** in one question |
| 4.34, 4.35, 4.28, 4.36 gone, deletion followed, requests, no holder, one author left out | 315 + 464 + 545 + 708 | Do relays keep and delete what they should? | yes. For 4.36 no cell has an audit yet: 0 of 43,661 (#2640, comment 20) | simpler / other way / ask | **join** in "what disappears". 4.36 waits and keeps its audit rows |
| 4.30 who names a relay, in five classes | 177 | One class of five is read. 3,601 CPU s and 142 GB of temporary writes in a day (#3063, comment 14) | no | other way | **simpler**: one count over the newest lists |
| 4.37 hashtags, apps, hosts and more | 75 | "No page may add a pass over the content" (statistics.md) | yes | simpler | **add** the pages (section 4) |
| 4.38 most answered events | 305 | "What is Nostr talking about today?" | yes | keep | **leave**; another order (section 4) |
| 4.39 zaps | 569 | People ask about money; receipts prove no payment | yes. Repeated invoices are 0.15% (#2640, comment 20) | ask | **simpler**: a sentence in place of the check |
| 4.25, 4.26, 4.29, 4.42 authors, lists, census | 512 + 229 + 627 + 1,117 | Ready tables answer in 2 to 20 ms, the record in 0.5 to 35 s (DECISIONS 73) | yes | simpler | theme of the statistics; here only what is shown |

### Pages, forms and texts

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 7.27, 7.29, 7.22, 7.21, 7.28 event, author, relay, two lists | 6,538 | The heart of the product | yes | simpler | **join** page and terminal in one sheet (B) |
| 7.6, 7.7 frame and forms of numbers | 1,914 + 1,208 | One place for the context of a number (DECISIONS 32) | yes. The terminal has a second set | simpler | **join** (B) |
| 7.23 four more tabs of a relay | 1,503 | For the owner of one relay | yes. Five blocks are questions with `relay=` | other way | **simpler**; the numbers stay on the relay's page (section 5) |
| 7.24 comparison | 539 | A person chooses between two relays | yes: one of the clearest pages (#2749, comment 32) | go | **leave**, drawn from two sheets |
| 7.25, 7.30 country, kinds | 745 + 1,473 | Questions that people ask | yes. They are statistics with other pages | other way | **join** with A; the addresses stay |
| 7.16 home and its first day | 1,068 | A new installation has no counts yet | yes | simpler | **simpler**: one home that says when numbers come |
| 7.10 cite, download, query | 1,160 | A researcher quotes a number | yes. SQL written by hand in 25 places: no | simpler | **simpler**: the frame writes it from the description |
| 7.12 the API explained in the installation | 854 | A page of 947 kB (#3068) | links of errors need a target | simpler | **simpler** |
| 7.11, 7.13, 7.15, 7.20 notes, sharing, box, About | 1,626 | One box takes anything; a stranger must learn whose view this is | yes | simpler / keep | **leave**, smaller. The numbers on About come from the code |
| 7.9 100 KB for a page | 205 | A stranger must not make a page large | yes. Counting bytes: no | simpler | **simpler**: a fixed number of rows and letters |
| 7.37, 7.38, 7.39 charts | 5,366 | People look at the picture first | yes. Three forms have no page | simpler / go | **simpler**: five forms. The unused ones **go** |
| 7.46, 7.47 typed documents, sums checked | 11,003 + 627 | Page, API and terminal show the same number | yes. A wrong sum: never shown | simpler | **simpler**: a total is worked out from its parts |
| 7.48 secret paths of relays | 184 | 447 of 19,286 addresses look like a secret (5.38) | yes | simpler | **simpler**: one type for a relay name that knows its reader |
| 6.2, 6.25, 6.26, 9.36 forms of a filter, CSV, box, references | 2,231 | People paste many forms | yes. Four forms of one filter: no | simpler / keep | **simpler**: one filter, that of NIP-01 with our fields |
| 6.40, 6.41, 6.28 OpenAPI, changes, small documents | 2,207 | The description is what is read | yes. Changes between releases: nobody uses the API yet | simpler / go | **join** with A; 6.41 **goes** |
| 9.31, 9.32 help, forms of output | 1,423 | 80 columns; a program gets JSON | yes. Three widths and ASCII signs: never shown | simpler | **simpler** |
| 9.37 a container that stays up for reads | 250 | A new container took 1.3 to 2.3 s, 3 to 6 s under load; `docker exec` took 0.1 s (DECISIONS 193) | yes, measured | ask | **leave** (section 5) |

### SQL and files

| Item: place | Lines | Reason found (source) | Still true? | Reader | Mine |
|---|---:|---|---|---|---|
| 2.42, 2.54 to 2.64 the views `bb.*` | 2,445 | A reader counts doubles as two without them | yes | simpler | **simpler**: about 15 views go, and each is described once |
| 2.43 the SQL command | 1,610 | Read only, safe on a terminal | yes. Taking each value apart: not worth it | other way | **simpler** |
| 6.39 recipes, export, MCP | 0 | The strongest door for research | yes | keep | **leave** |

## 2. Real faults that any new form must still prevent

- **A question gets another answer by another door** (#2745). Today it happens again: for one event the page says "3 of 4 write relays" (`event.html:10`, only served) and the terminal can say "4 of" (`render/event.rs:117`, served and announced).
- **A 0 where nobody asked** (#2848).
- **A page that fails for ever:** a list that ran out of budget threw its rows away, and the same request failed again (#2672, row 4).
- **A hidden event that shows itself by its cost.** Until #2828 a visitor could tell a hidden event from an unknown id by what the answer cost.
- **Growth that is none:** old months held few relays, and the chart rose (#2749, comment 32).
- **A pushed event on top:** 1,386 reactions of 1,386 keys, none of them known (#3063, comment 9).

## 3. Proposals

### A. Each question is described once

**Today.** `meaning.rs` already lists for each question its sentence, parameters, views, field and headline. Yet the route, the command, the form on the page, the API text and the page are each written again by hand.

**Proposal.** This one description gets the missing parts: the path, the type of each parameter, the columns, the base of each share, and how rows are ordered. From it come the route, the flags, the form, the OpenAPI text, the table, the CSV, the link to cite and the JSON. The SQL and the picture stay with the question. There are two shapes only: rows over time, and a ranked list.

**Why.** A new question today touches many files. The first fault above came from two tellings of one thing.

**Gain.** Readers' estimates: pages 4,700, skeleton 1,400, command tree 900, second wiring 690, OpenAPI 260. These overlap; I would promise about 7,000 lines, not the sum.

**Loss.** Special touches of single pages. The matrix of 30 relays becomes a list.

**What could go wrong.** A description that must hold each exception becomes a language of its own. Stop rule: if three questions need a field that only they use, those questions keep code of their own.

### B. Each thing has one sheet for page and terminal

**What it is.** One function turns a document into sentences, facts and tables. The page and the terminal only draw it. #3068 has decided this. The trial for the event took 158 lines, against 2,094 today.

**Gain.** For the five pages and lists about 4,000 lines (sum of readers' estimates), and the terminal texts of theme (f).

**What could go wrong.** The trial was on paper, and four facts were still missing from it (#3068, comment 5). #3068 has a stop rule: more than 300 lines for the event, and the form comes back for a new look. I agree with that rule.

### C. How a list finds its rows: a third form, to be tried

**What it is today.** Before each piece of a read the program asks the database what each way would cost. One such question costs 277 to 332 ms of CPU over all months of `events`, and 2 to 8 ms in the smaller indexes (#2947).

**Two forms that are not enough**

- *Send the read with a limit and see whether it is refused.* Measured on 458 M events with 1,000 filters: 317 to 352 of them read more than four times the best way (#2947, comment 6).
- *Fixed rules by shape.* The product had a fixed list before #2672. It failed for a relay with a kind, and for many authors with one tag.

**Proposal.** Fixed rules, with two additions:

1. Each condition that an index holds is tested in that index, not on the event. This was the true repair in #2672, and it must not be lost with the estimates. The two worst shapes of the test (a person with a kind and no time; a tag alone) have a clear rule: `by_author` and `tags`.
2. Only where two ways are truly possible (a relay with a kind, many people with a tag), try each in turn with a small row limit, then with four times that limit. `events` is always last.

**Doubt that I cannot remove by reading.** The second addition is close to the form that failed, and #2947 does not say why it failed. One possible reason: the engine refuses by the rows that it *could* read, also when it would stop early (my guess). Then the second addition fails too, and only the rules remain.

Two tags together stay the hard case: 0.8 s in the middle, 14.7 s at most. The rarer tag leads.

**Proof needed.** The same 1,000 filters, before any code. If this form is no better than today's, the estimates stay and only their many small rules go.

### D. One reader follows what arrives

**What it is.** Two pieces of code walk the same table `by_arrival`: one for HTTP, one for open subscriptions of the relay. They become one walker with a position.

**Why both doors stay.** An open subscription misses what comes while the client is away. The export has no gap, but no seconds either. Only the walk by arrival gives both. An archive that programs copy needs it.

**Gain.** About 400 lines (estimate). **Loss.** None that I found.

### E. Three ready rows in place of work at each view

| Row | Written by | It ends |
|---|---|---|
| One for each relay: state, software, place, speed, what we keep | the census, at the end of a round | lists that took 3 to 4 s, and the second judge of 7 days of checks |
| One for each month: relays read, relays covered | the night | 605 to 717 ms and 234 MB for the coverage of one month |
| One for each question and day: its first number | the night | 11 of 22 rows of `/stats` that today have no number |

**Loss.** A list of relays can be one round old (about 5 minutes). It must say "checked at".

**What could go wrong.** A dead census leaves old rows that look fresh. So the row carries its time, and the list says it.

## 4. What the archive can tell, and nobody sees

I compared every table with the code that reads it. These are counted each night, and no page and no command shows them.

| What it could tell | Where it is | Can it be shown now? |
|---|---|---|
| With which apps events are written; what bridges bring | `facet_month` | **Yes, with its base.** Only 5.0% of the events of the test corpus name an app |
| Replies, quotes and posts of one's own | `facet_month`, value `note` | **Yes.** #3063, comment 10, says "not counted". That is wrong |
| Hours of the week, size of events | `facet_month` | **Yes**, by month; the hour is the author's clock |
| Hosts of pictures; reasons of reports | `facet_month` | **Yes** |
| Hashtags | `facet_day` | Counts: yes. "How many keys used it": only as a range, because keys do not add up over days |
| How many relays one needs to see 50, 90, 99% | `bb.relay_cover` | **Yes.** #3063, comments 9 and 10, says "not counted". It is, in the order of size. That is not the smallest set, and the sentence must say so |
| Who is new, who stayed, who left | `author_cohort` | **No.** See below |
| How long authors live, on how many relays they are | `author_dist` | Mostly noise, for the same reason. Ten of eleven rows are unread |
| How events are spread over relays | `relay_day` | **Add.** Half of the relays have under about 6,000 events; the largest 100 have 73% of the copies (#3063, comment 12) |
| Which relays send events with a wrong signature, or refuse a rule | `sessions.rejected` | **Add**, as a count of relays by reason. Only the raw SQL view has it |
| Which relays came and which went | `relay_state_log`, `relay_census_day` | **Add** a short list "in the last 30 days" |
| How much of a relay list is true: declared, seen, not asked | `relay_declared` | On the page of one relay only. A total for all is worth a try |
| Which relays give private messages to anybody | `restricted_served` | As a count only. A list by name would tell an attacker where to ask |

**Why "new authors" would be false.** The table counts each key that signed anything. In October there were 3,655,103 keys: 3,544,187 with a relay list, 23,742 with a note (#3063, comment 11). Such a page would show millions of new people, who all leave a month later. So the table of author days needs one more bit: "did something", which means wrote, reacted, reposted or paid. Then the same tables tell the truth. Cost: one more bit in rows that exist already. The months of the past must be counted once again.

**Known keys first, but known to whom?** #3063 puts events first that known keys answered. "Known" comes from the ranking, and `[rank] seeds` is empty by default. So a new installation would still show pushed events first. A second sign needs no seeds: **keys that did something on at least two earlier days.** Of 3.59 M new keys in October, 3,574,471 signed on one day only, so this removes nearly all of the throwaway keys. An attacker can wait a day, so it is weaker than the ranking, and the page must say which of the two it used. Not measured: the cost of the look-up for each night.

**The seven subjects.** #3063 replaces 19 questions with seven pages: what is published, who writes, what they talk about, the relays, where events are, what disappears, zaps. I tested this against the ten tasks of the stranger (#2749, comment 34).

- Eight tasks find their place more easily.
- Task 3 (which of two relays) needs the comparison.
- Task 6 (did use grow) needs coverage in the picture itself, not on another page.
- **"Little text" is at risk.** Seven pages with three to six pictures are 21 to 42 pictures. The first page must stay seven sentences with one number each.
- The addresses of single questions must stay, because programs and citations use them. The seven subjects are pages; they are no new API.

## 5. What stays, and why it earns its place

- **Comparison of relays (7.24).** The reader says that a list with two addresses does the same. A list has no shared events and no "opens faster". It was one of the clearest pages for the stranger. With sheets it is two sheets side by side, so it becomes cheap.
- **Three answers in the outbox check (6.20).** The reader proposes: "this relay was seen with 480 of your 500 notes". For a relay that we never read this gives "0 of 500", and the author blames the relay. The stranger's task 4 names just this trap: five of six relays were not collected. So keep **has it / asked, not there / not asked**. The tests for retention and prunes can go. About 200 of the 350 lines remain as a gain (my estimate).
- **Numbers of one relay on its own page (7.23).** The reader turns five blocks into five links. The owner of a relay looks for exactly this, and wants one page. The blocks come from the same questions (A), so they cost little.
- **Private messages for the one who proves the key (6.37).** These kinds are stored in any case. Without this door they are stored for nobody but the operator. A person whose relays died can get the messages back here. That is what an archive is for.
- **Search (6.45).** It is the first thing that a person tries in an archive. Accents, Chinese and Japanese need the own rules for words. How many such texts we hold is not known: count them before anybody drops the rules.
- **The archive as a relay (6.42) and SQL (6.39).** The first needs no new code in any client. The second answers what we did not think of.
- **The container for reads (9.37).** The reader did not know the measurement. It is in DECISIONS 193, and it is large: 0.1 s against 1.3 to 6 s. The proposal to use `serve` was already refused there, because each role holds the password of a writer.
- **Exact counts (6.10).** A wrong number under the name of an observatory costs more than 750 lines.
- **Proof that a relay lacks an event (6.18).** This is the one thing that only this product has.
- **Asking the owner:** the older day (4.14), rank from any key (6.23), and what is hidden from a visitor (6.36). My advice: drop, drop, keep.

## 6. What I tried to break, and what broke

| Attack | Result |
|---|---|
| **C: a page ends where the row limit is reached** | **broke.** Hidden events count as rows. A stranger compares where the page ends and learns that a person has private messages. So the hidden kinds must stay in a part of their own as long as pages end by rows. This links two decisions that others judge apart |
| C: a filter that nearly never matches, at 10 billion events | **broke.** Many empty pages, each with "go on". HTTP may do that. A relay client waits for "end of stored events". Repair: the relay goes on by itself until its time ends, then closes with a reason |
| C: two tags that are both frequent | not solved. 14.7 s was the worst case on 458 M events. It ends as a short page |
| C: a slow disk | the time ends before the row limit, and that piece is lost. Repair: the next piece is smaller. Not measured |
| **"Known keys first" on a new installation** | **broke:** there are no known keys. Repair in section 4 |
| **"New, stayed, left" shown as it is** | **broke:** false by a factor of about 150 in October, if notes are the measure |
| A: a question with a form of its own (which relays hold the same) | broke in part. Repair: the second shape, and the stop rule |
| **One count over the newest lists for "who names this relay"** (4.30) | holds for the relay's page, but the other class rows (size and age of lists) are gone. Nobody reads them today |
| **The page asks the view, so that SQL stands once** (2.42) | **not known.** A view that ranks all months may read all months for one. Try three: `kind_day`, `relay_cover`, `replication_summary`. If one is slow, the view is made from the SQL of the page, not the other way round |
| E: the census is killed in the middle of a round | holds: old rows with their time |
| E: a relay came up two minutes ago | a list says "not checked yet" for up to one round. #2735, row 13, asks that a live connection counts as proof. So the census must read the state of collect when it writes the row |
| E: coverage without the kind | broke for a kind that is not stored. Repair: `left_out` names the kind |
| D: the client is away for 40 days | broke, as today: the table holds 35 days. The answer must say "take the export from day X" |
| B: a text of a stranger in a shared sheet | holds, if a stranger's text is a type of its own, as #3068 says |
| 9.37: reads in the container of `serve` | broke: DECISIONS 193, secrets of a writer |
| Followers from the follow lists | holds. The number is a day old and must say so. A filter with a time cannot use it |
| NIP-77 with 250,000 records a session, as the reader proposes | **may break other clients.** Ours cuts the time by itself. Whether strfry does so is not known. Keep 1 million for each session and allow fewer sessions |
| One description, and a stranger sends odd values | holds: one parser for each type, better than today |
| The smallest machine, first day | seven pages without a number. Repair: each says when its number comes, and the live counter stands on the home |
| 10 billion events | ready tables grow with days, not with events. The facets grow with (month × kind × up to 1,000 words × insert day). Without the older day (4.14) the last factor goes. This is the best argument for dropping it |

**What did not break:** one description, one sheet, one follower, one list of what is left out, one rule for marks.

## 7. Order that I recommend

1. A and B for one question and one event, whole, on every door. Then judge.
2. The bit "did something", and the second sign for known keys. After that the pages for apps, replies, hours, and "how many relays one needs".
3. The three ready rows (E). Then measure again whether kept answers (6.13) are needed.
4. The trial of C on the same 1,000 filters, beside the code of today. First find out why the form with the limit failed. Decide hidden kinds only after it.
5. What goes alone, with no new design: 6.11, 6.12, 6.21, 6.34, 6.41, 7.32, 7.38.
