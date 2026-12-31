# What one installation cannot know

BigBrotr shows what **one host** saw on the relays that it read. This page has the limits of every answer, so that you can say
how far a number goes. For what each number counts: [How it is counted](methods.md).

## It is one point of view

- **Other relays.** An event that no relay of yours has is not here. "On no other relay" is on no other relay *that you
  collect*, and never "nowhere else".
- **Another place.** A relay can be down for this host and up for the rest of the world. It can also refuse this host alone:
  then the word is "refuses this installation", and never "down".
- **Before you started.** History brings the old events that the relays still have. What they deleted before you asked is gone,
  and nothing says that it was there.

## A count is of what was asked

A relay that nobody asked for a month looks as if it had nothing in that month. So each count that depends on it has the number
of relays that were asked and answered: the [coverage](coverage.md). In the first weeks it is low for old months, and it grows.

The same rule holds for one event: BigBrotr says `absent` only with a proof, and `unknown` with the reason when it has none
([Has a relay this event?](presence.md)).

## Two clocks

| Time | Who writes it | What it can prove |
|---|---|---|
| `created_at` | the author of the event | nothing: a program can write any date, past or future |
| `first_seen`, `insert_day` | the clock of your host | that the event was here at that time. Not that it was new: history brings old events today |

The first time at which an event was seen is not the time at which it was published. Only events that came live, on an open
connection, have a delay, and it is as right as the two clocks.

## What the relays do not show

- **Private messages, gift wraps** and some other kinds are given only to their author or receiver. A relay with a million of
  them answers a stranger as if it had none. These *restricted kinds* are in no count of relays, and never `absent`.
- **Private messages and other events that are encrypted whole** are stored without their content, unless you ask for it. Who
  wrote to whom, and when, is in the open part of some of them, and that is stored. A list can have some encrypted items, as
  a list of mutes: it is stored as it came, and nobody here can read these items.
- **A deletion** is a request. The event stays in your record with a mark, and each relay decides for itself. An event that
  is gone from a relay with no request can have been removed, lost or expired: the reason is known only when an event or a rule of the
  relay states it.
- **How an event came to a relay.** Clients send to many relays and some relays copy from others. The order in which it
  arrived here is not the way that it took.

- **A second that a relay does not give.** Some relays always close the connection at one event, and some hold more events in
  one second than they send at once. BigBrotr then reads all around that second and counts it as not read: the
  [coverage](coverage.md) of the relay has it as `saturated`. `./bigbrotr relay sync` asks the relay for it once more.

## What your own settings leave out

- A kind at `skip` is not stored, and its number is "not known", not 0. A kind at `meta` is stored with no content and
  almost no tags, so a search and a count of tags cannot see it. `./bigbrotr kinds` shows the level of each kind.
- With `provenance = "off"` nothing says which relay had an event.
- `keep` and `./bigbrotr prune` remove events. The statistics keep the counts of what was seen.
- **Imported events** came from another program. They count as "a relay had it", and never in a time, because the clock was another
  one. Each answer names the imports that it holds.

## Two names of one relay

Many relays answer under more than one address. BigBrotr tests which addresses are one relay, and counts it once. The test can
be wrong, or not done yet, so the number of relays can change with no relay added or gone. An answer names the version of this *relay
map* that it counts by.

## Marks on a relay

`violation` means that a relay sent false data: events with a wrong id or signature, or a list with many ids that it then did
not give. `inconsistent` means that two of its answers do not agree. Neither says why: a fault, a full disk and a wrong clock look
the same from here.

## So how do I say it?

Say what was measured, from where and when, and leave out what it might mean: "of 1,482 relays that this installation read, 1,294
of them for the whole month, ...". No number here is a proof of censorship, of the quality of a relay or of the number of
people. [How to cite](cite.md) has the words that make a number one that others can check.
