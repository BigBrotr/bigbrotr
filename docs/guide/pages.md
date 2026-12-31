# The pages in a browser

`./bigbrotr open` prints the link that opens them on this host, and [Open it to others](public.md) says how others get in. A page
has no number of its own: under "Cite, download, query" stand the command, the JSON document and the SQL that give the same one.

An address holds the whole question, with its filter and its period. Copy it, and another reader of this installation sees the
same.

## Home { #home }

**The large numbers are of the last whole month.** "Events seen, May 2027" counts the events with a date in May that this
installation has seen, and the line under it compares them with April. There is no percent when the two months were read from
different shares of the relays: the difference would then be mostly in the reading. "Relays up, now" is of this minute.

**What changed** has the numbers of earlier months that are not what they were a week ago, each with both values. History that
comes in late raises an old month, and so does an import.

**On the first day** no day is counted yet. Home has what came so far, says "so far" beside each number, and names the hour at
which the first counted day stands there.

**An installation that does less begins with what it does**: the relays that are up when it
[only checks relays](monitor-only.md), the events imported when it only holds an import.

## The box { #box }

Paste what you have: a hex id, `note1…`, `nevent1…`, `naddr1…`, `npub1…`, the URL of a relay, a kind, or words. An id, a key, a
relay or a kind opens its page, and words open the list of the events that have them. A text of 64 hex characters can be an event
or a key: when it is both here, the page asks. Never paste a secret key (`nsec1…`). The box refuses it and does not repeat it.

## Search in the text { #search }

A search is the list of events with words in it: `/events?search=lightning`. The other fields of the list narrow it, and the
newest event stands first. Three things are good to know:

- **Which kinds.** Only the text of the kinds under `[search]` in `bigbrotr.toml` has an index. A line under the list says so and
  leads to their names.
- **How far back.** The index is built month by month. While it is being built, the page says from which time on it can answer,
  and never that nothing matches where it did not read.
- **Where a page ends.** A search over a long time stops at its limit of work and says to which time it read. The next page goes
  on from there. A shorter period reads less.

With `enabled = false` under `[search]` there is no index and no search. In SQL [recipe 10](sql-recipes.md#10) finds a word too,
and reads much more for it.

## A word in the place of a number { #words }

A number that is missing has a word that says why, and is never 0:

| Word | It means |
|---|---|
| `not collected` | the installation does not ask for this: it only checks relays, only holds an import, or leaves the kind out |
| `not measured here` | nothing here measures it: the census is off, or the tags that it needs are not stored |
| `not recorded` | which relay had an event was not written down then (`provenance = "off"`) |
| `not asked again yet`, `not tested` | the check that would tell has not run |
| `not counted yet` | a day is counted after midnight UTC, by 00:30, and some months after their end |

What stays unknown in every installation: [What one installation cannot know](not-known.md).
