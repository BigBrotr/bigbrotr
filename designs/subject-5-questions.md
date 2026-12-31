# Subject 5, the list: what the archive can tell a person

Part of `subject-5.md`. This is the first step of #3063. The proof that nothing of the record is forgotten is `subject-5-columns.md`.
Rows of final.tsv are given in brackets.

## How to read it

Seven subjects, seven pages, each at `/subjects/<name>`. A page shows its questions in this order, from top to bottom. Each question has the same name in the address (`/stats/<name>`), in the API (`/v1/stats/<name>`) and in the terminal (`bigbrotr stats <name>`). The first question of a page gives the first sentence of the subject on the home page.

**What every question does.** It is said here once and holds for all rows below.

| Rule | What a person sees |
|---|---|
| Its day | "Counted to 29 December." A number has a day, a source and a rule version. |
| Its base | "1,294 of 1,482 relays read for this month. Not read: a, b, c", the largest first. It comes from the ready row of the month (N.22). Questions marked *no base* do not depend on it. |
| Still coming in | A month whose history still arrives says "still being collected". It has no arrow and no change in percent. |
| Three numbers of keys | all keys, keys that **did something**, keys that are **known**. The second one is the headline. |
| A large source | When one app, bridge, key or relay gives more than a tenth of a number, the sentence names it. |
| Little | Under 20 cases there is no share and no rank. The page says how many cases there are. |
| Not known | One of five words: not yet; not kept here; private or off; ask for less, or failed; not known. Never 0. |

**Did something** (N.1): the key signed a note, reply, article, picture, video, comment, reaction, repost, report or payment. A profile or a list alone is "set up". The kinds stand in one list in `core`: 1, 6, 7, 16, 20, 21, 22, 1111, 1984, 9321, 9734, 9802, 30023. A payment counts when the key itself signed the event. The sender that a receipt names does not count: anybody can write that name.
**Known** (N.2): with seeds, a key above the floor of the last ranking (1 divided by the number of keys). Without seeds, a key that did something on two earlier days. The page says which of the two. No page says real, fake, bot, spam, user or people.

**Costs.** *Read*: what a visitor waits for. *Night*: CPU of the count. **M** measured, **C** computed from a measured number, **E** estimate. "Ready": the page reads counted rows. Their number grows with days, kinds and relays and not with events, so ten billion events do not change it (C). All counts of copies and events of one heavy day (621 M copies) took about 45 minutes of CPU in one read (M for five counts, C for all).

## 1. What is published (`/subjects/published`)

| Question, name | Exact definition | From | Made honest by | Picture | Cost |
|---|---|---|---|---|---|
| **How many events were published?** `events` [4.19] | Different event ids by the day or month that the author wrote, each once on all relays. Also events that were later replaced or deleted. By kind, family or NIP. | `kind_day` | base; still coming in; large source; a date in the future is not in a month | columns over time | read 13 to 20 ms (M) |
| **Which kinds grow, and which are new?** `events` with `by=kind` [7.30] | The same count, ranked. The change is against the month before. A kind is new in the first month in which it has 10 events from 3 keys. | `kind_day`; `author_volume_month` for the keys | no change against a month that is still collected; a kind with one key says so | ranked bars, change beside | read 16 ms (M) |
| **With which apps?** `apps` [N.3] | Events that carry a `client` tag, by its first value. | `facet_month` | "Only 5 % of events name an app" (M) stands first; the value is what the event says, nobody proves it | ranked bars | ready; night in the read of values |
| **What do bridges and importers bring?** `apps` with `by=bridge` [N.3] | Events with a `proxy` tag, by its protocol. | `facet_month` | share of all events of the month | ranked bars | as above |
| **Posts, replies or quotes?** `posts` [N.4] | Kind 1: a reply has an `e` tag that is not a mention; a quote has a `q` tag; all others are posts. Each note is in one group, reply before quote. | `facet_month` | base | three lines over time | ready |
| **When do people write?** `hours` [N.5] | Events of the kinds that do something, by hour of the week in UTC. | `facet_month` | "the clock is the author's, the hour is UTC"; one large source named | strip of 7 rows and 24 columns | ready, 168 rows a month and kind (C) |
| **How large are events?** `sizes` [N.5] | Bytes of the content, in steps of four, by kind. | `facet_month` | the content is counted, not the whole event | columns by step | ready |

## 2. Who writes (`/subjects/writers`)

| Question, name | Exact definition | From | Made honest by | Picture | Cost |
|---|---|---|---|---|---|
| **How many keys did something?** `authors` [4.24, N.1, N.2] | Different keys with an event of the list above, by the day or month that they wrote. Beside it all keys, and the known ones. Keys that sign once for one message (kind 1059 and its like) are never authors. | `active_authors`, `known_authors` | "a key is no person"; three numbers; known counted by one ranking for all periods, with its day | three lines | ready. Night 1.5 s for 14.7 M author days (M). A month with 4 M keys in pieces. Known: 1.7 s for 100 M rows (M), 20 s for 1,000 M (C) |
| **Who is new, who stayed, who left?** `newcomers` [N.11] | By the first month in which the key did something: new, active again in the month after, back after a pause, not seen since. | `author_cohort` | the first month moves when old history arrives, so months still collected are left out; "left" only for months that ended 60 days ago | columns with four parts | whole table 11.5 s, 3,903 rows (M, old rule) |
| **How much comes from the few?** `few` [4.25] | Of the events of a kind in a month, the share of the 10, 100 and 1,000 keys with the most. Also in how many events a key has: 1, 2 to 9, 10 to 99 and so on. | `author_volume_month` | asked for one kind; without a kind it takes the notes, because importers rule the sum; the largest key is named | one bar, cut at 10, 100, 1,000 | 4.7 s a month, 4,728 rows (M) |
| **Whom does the network follow?** `/rank` [4.40, 6.22, 7.35] | PageRank over the newest follow lists from the seeds of this installation. | `rank` | "the opinion of these seeds"; no seeds: no rank, and why; the day of the run | ranked list | 178 CPU s and 494 MB for 50.7 M follows (M) |

## 3. What they talk about and point to (`/subjects/topics`)

| Question, name | Exact definition | From | Made honest by | Picture | Cost |
|---|---|---|---|---|---|
| **What do people talk about?** `hashtags` [N.6] | The `t` tags of notes, lower case, each once in an event. By known keys first; all keys beside. For a month the number of keys is a range: at least the largest day, at most the sum of the days. | `facet_month` | known keys lead the order, one link gives the order by all; staging had 130,377 keys on one tag, 5,200 on the next (M) | ranked bars | 0.33 to 0.51 s and 255 to 322 MiB for 3 M uses of one day (M) |
| **What was answered most?** `cited` [4.38] | Events of others that were answered, quoted, reposted, reacted to or zapped on one day of arrival, by different keys. The author of the event is left out. | `cited_day` | known keys first: 398 of 412 against 0 of 1,386 (M); an event that is not stored here says so; a deleted one shows its mark and no text | ranked list with the first words | 49 to 99 CPU s a night (M) |
| **Where do pictures and videos lie?** `hosts` [N.5] | Host names in the `imeta` tags. | `facet_month` | only events that use the tag; how many do | ranked bars | ready |
| **What is reported, and why?** `reports` [N.5] | Kind 1984 by the reason in its tag. | `facet_month` | a report is a claim; reporters who are known beside all; no name of a reported key | ranked bars | ready |

## 4. The relays (`/subjects/relays`)

| Question, name | Exact definition | From | Made honest by | Picture | Cost |
|---|---|---|---|---|---|
| **How many relays answer?** `relays` [4.42] | Relays that opened a connection and answered a read in a finished round of the day. Beside it all that are known, and how many addresses they have. By software, country, network, sign-in, payment, declared NIP. | `relay_census_day` | *no base*: the census says how many it asked; a day without a census is empty, not 0; rounds that failed on our side are left out; country is that of the address, "behind a CDN" is a group of its own | line over days; ranked bars for a fact | ready, 2,000 to 3,000 rows a day (E) |
| **Who can be reached, and how fast?** `reach` [4.42] | Seconds reachable, divided by seconds judged, for the last 30 days; median time to open and to read. Never one score. | `relay_state_day` | hours judged stand under the share ("of 650 h"); clearnet and Tor never in one order; "from this place" | ranked list, two numbers | about 600,000 rows for 20,000 relays and 30 days (C) |
| **How are events spread over the relays?** `sizes-of-relays` [N.8] | Relays by the number of events seen on them: none, 1 to 9, 10 to 99 and so on. | `relay_day` | relays read whole apart from the others; "the largest 100 hold 73 % of all copies" (M) | columns by step | from ready rows; from the copies it was 4 s (M), so not from there |
| **Which relays send wrong events or refuse?** `refusals` [N.9] | Relays with at least one session in 30 days that had a wrong signature, a wrong id, or ended as refused, by reason. | `relay_state_day`, four columns counted at night from the `sessions` of the day (`rejected`, `status`) | "refused us": it can be us; a relay needs 3 sessions | ranked bars; each leads to its relays | ready; night one read of up to 930,000 rows (C) |
| **Which relays came, which went?** `changes` [N.10] | First answer ever, or no answer for 30 days, in the last 30 days. | `relay_state_log` | days on which our own line failed count for nobody | two short lists | some hundred rows (E) |
| **Which relays do authors name?** `named` [4.30] | Different keys whose newest relay list names the relay. | newest rows of `write_relay_span` | known keys first; "a list is a wish, not a proof" | ranked bars | one group; 26 s CPU for a slice of the old form (M), to be seen after #3123 |
| **How many relays give private messages to anybody?** `open-inboxes` [N.29] | Relays that gave a message of kind 4 or 1059 to a session without sign-in in 30 days. A number, no names. | `restricted_served` | of how many asked; the page has no list and the API has none; an operator sees the names | one number | ready |

## 5. Where events are and how they travel (`/subjects/spread`)

| Question, name | Exact definition | From | Made honest by | Picture | Cost |
|---|---|---|---|---|---|
| **On how many relays is an event?** `copies` [4.21] | Events of a month by the number of different relays that ever gave them: 1, 2, 3 to 5, 6 to 10 and so on. By kind. | `replication` | base; "another relay can have it"; two addresses of one relay count once | one bar in steps; line of "one relay only" | read 19 ms (M); night 11 CPU s (M) |
| **How many events depend on one host, network, country or software?** `copies` with `by=` [4.23] | Events whose every known relay is in one group. | `holder_month` | the share of events whose relays have no known group stands beside it | ranked bars | 26.3 s a month, 1,510 rows (M) |
| **How many relays does one need?** `needed` [N.7] | Relays in the order of their size, until 50, 90 and 99 % of the events of the month are seen. | `holder_month`, rows `cover` | "in the order of size. A cleverer choice needs fewer." | rising line with three marks | ready |
| **Which relays hold the same?** `overlap` [4.22] | For one relay, the others by the share of its events that they have too. Pairs of the 1,000 largest with 10 shared events or more. | `overlap` | asked from one relay; without one, the number of groups of equal relays; month and both sizes | ranked bars | ready; night 17 CPU s (M) |
| **How fast does an event travel?** `arrival` [4.33] | Two times of events that came live: from the author's date to the first relay, and from the first relay to the others within 7 days. | `arrival` | only months in which this site listened; "our clock"; dates in the future or late by a day are counted apart; steps double | two bars (half, 95 %) for each number of relays | 27 to 29 CPU s for two days (M) |
| **Which relay has events first?** `first` [4.33] | Share of its live events that a relay gave first, and the half value of how much later it was for the others. | `arrival`, by relay | the order is that seen from here; relays with 100 live events or more | ranked list | ready |
| **How much of the past was read?** `/coverage` [6.15, 7.26, N.22] | For each month: relays asked, relays whose whole month was read. | `coverage_month` | it is the base of all others | strip of months: full, part, none | one row a month |

## 6. What disappears (`/subjects/gone`)

| Question, name | Exact definition | From | Made honest by | Picture | Cost |
|---|---|---|---|---|---|
| **How much do authors take back?** `deletions` [4.28] | Requests (kinds 5 and 62) by month; events here that they name; "asked, and never seen here" is the rest. | `deletion` | base; a request is no proof that a relay obeyed | columns with two parts | ready |
| **What do relays no longer have?** `gone` [4.34] | Events that a relay had and did not return when asked by id again, by cause: replaced, deleted, expired, older than the relay keeps, no known cause. | audit rows (`transitions`) | of how many asked again; under 20 asked there is no share; "not returned" and never "lost" | bars by cause | 5 s for 319,163 rows of a month (M), so counted at night |
| **Do relays give what they list, and list what they have?** `checks` [4.34] | Two shares. Of the ids that a relay listed and we asked for, those that it did not give. Of the ids that it did not list and we asked for in the daily test, those that it had after all. | `sessions.listed_not_served`, `samples` | never one number; 20 answers or none; "caught hiding since ..." only from `relay_mark` | ranked list | ready, about 200 rows a night (M) |
| **Do relays obey a deletion?** `obeyed` [4.35] | Of the events that a deletion names and the relay had when it received the request, how many it still gives at the next check. | the checks of 1.16 | only relays that were seen with the request; "not asked again" has its own part and a date | bars: gone, still there, not asked | the old way was 3,662 CPU s for 1,076 rows (M); now a count of rows (E: seconds) |
| **How far back do relays go?** `keeps` [2.56] | Relays by the age of the oldest event that they still give: 7 days, 30 days, a year, all. | `retention` | the measured limit beside the stated one; relays not tested are a part of their own | columns by step | some thousand rows (E) |

## 7. The zaps (`/subjects/zaps`)

| Question, name | Exact definition | From | Made honest by | Picture | Cost |
|---|---|---|---|---|---|
| **How much do zap receipts claim?** `zaps` [4.39] | Sum, number and middle step of the amounts of kind 9735 receipts whose invoice can be read and fits its request. By month, receiver, event or stated sender. | `zap_month` | "A receipt is a claim. We do not see the payment." Receipts that do not fit are counted apart. "About 0.15 % of invoices repeat" (M) in place of a check | columns over time | ready; 10 to 51 CPU s a night (M) |
| **Who signs the receipts?** `zaps` with `by=signer` | Share of the 10 largest signers. | `zap_signer_month` | names the signer when it has more than a tenth | one bar | ready |

## The pages of one thing

These have no list of their own. They are the same questions with one value fixed, and the sheets of `subject-7.md`.

| Page | Questions on it |
|---|---|
| A relay | `events`, `relays` (its facts), `reach`, `first`, `overlap`, `gone`, `checks`, `obeyed`, `keeps`, `named` with `relay=` |
| A kind | `events`, `few`, `copies`, `arrival`, `sizes`, `hours`, `gone` with `kind=`, one line what the kind is |
| An author | kinds, relays, followers, follows gained and lost by month (from the start of this installation), what others did with the events, zaps received. From `author_kind`, `author_relay`, `author_counts`, `follow` |
| An event | where it is, answers, reactions, reposts, zaps; from the record itself |

## Four candidates, and what lets them in

They are counted in a read that is made anyway, or need one statement. final.tsv does not name them. The author of this subject runs each statement once on the record of staging. It comes in when its answer says something that no other question says and its first ten rows are what the sentence claims. Else it stays an example in the guide for SQL.

| Candidate | Statement | Falls out when |
|---|---|---|
| With what do people react? (kind page of 7) | the `reaction` values of `facet_month` | `+` is over 95 % |
| Which tags do events carry? (every kind page) | the `tag` values of `facet_month` | a stranger learns nothing from the names |
| How many follows are made and ended in a month? (page 2) | sum of `follow_month` | one client that sends lists again rules it |
| At which domains do profiles have their name? (page 3) | kind 0 of `current`, domain of `nip05` | two domains have over 90 % |

## What the archive cannot say

One place says it, `/about`, and the seven pages link there: who read an event; how many persons stand behind keys; what private messages say; what relays outside this installation hold; whether a zap was paid; where an author lives; whether an event that nobody gives still exists.

## Left out, with the reason

| Question of the old product | Why |
|---|---|
| Events that no relay has any more; relays that leave out one author [4.36] | Not dropped, **later**. In the form of today 0 of 43,661 cells had an audit (M). No other tool answers these questions, so they come back in a form that can: relays are asked directly for the events of a sample of authors and for events that they had, each day |
| Eleven distributions over all authors [4.25] | nobody read them. SQL over `author_kind` and `follow` gives them |
| Headline log as a page [7.32] | "first shown as" stands beside a number that moved |
| Do authors write where they say, over all relays | it needs an audit of each cell. For one author the page says it |
| Texts that look like a secret key | the count is made, for SQL only. A public number would invite a search for them |
