# How many relays could have had it?

"300 events were seen on no other relay" says nothing without a second number: how many other relays were asked, and
answered for that time. This number is the **coverage**, and BigBrotr prints it beside each count that depends on it.

## What covers a time

A read of a relay covers a range of time when it asked for every event of the range and ended well. A read that the relay
refused, cut or left without an end covers nothing. So a new installation has little coverage of old months: it grows as
history goes on.

Covered: the relay was asked for all of this time and answered to the end. At a relay that cuts its answers by size or
leaves events out, single seconds can still lack events, and no answer shows it.

`./bigbrotr relay show` with a URL has it for one relay: the line `history` says how far back it is read, and whether that
goes on: `back to 2025-10, still asking`. At the end it says `all of it, from 2021-03`, which is all that the relay gave: a
relay can drop old events and not say so. A part that is missing is named: `from 2021-03, but for 3 d 4 h`. For all relays,
by month, ask the view `bb.coverage_month` in SQL.

## "On no other relay"

On a terminal of 120 columns or more, `./bigbrotr relay list` has the column `ON NO OTHER` with a month: the share of the
events of the relay in that month that were seen on none of the other relays that the installation collects. Restricted
kinds are left out ([why](presence.md)). `of N covering` is the number of those other relays that covered the month and
could have had the events:

- With a large N, the relay is really alone with these events.
- With a small N, most relays were not asked yet. Look again later.

"On no other relay" is never "nowhere else": a relay that you do not collect can have the event.

The views of the counts carry this number beside the count: [Questions and views](sql-questions.md) names them.
