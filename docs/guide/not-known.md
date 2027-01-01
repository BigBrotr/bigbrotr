# What one installation cannot know

BigBrotr shows what **one host** saw on the relays that it read. This page has the limits of every answer, so that you can say
how far a number goes. For what each number counts: [How it is counted](methods.md).

## It is one point of view

- **Other relays.** An event that no relay of yours has is not here. "On no other relay" is on no other relay *that you
  collect*, and never "nowhere else".
- **Another place.** A relay can be down for this host and up for the rest of the world. It can also refuse this host alone:
  then the word is "refuses us", and never "no answer".
- **Before you started.** History brings the old events that the relays still have. What they deleted before you asked is gone,
  and nothing says that it was there.

## A count is of what was asked

A relay that nobody asked for a month looks as if it had nothing in that month. So read each count against the number of relays that
were read for its time: [How many relays could have had it?](coverage.md) In the first weeks it is low for old months, and it grows.

The same rule holds for one event: BigBrotr says `not found` only with a proof, and `not checked` when it has none
([Has a relay this event?](presence.md)).

## Two clocks

| Time | Who writes it | What it can prove |
|---|---|---|
| `created_at` | the author of the event | nothing: a program can write any date, past or future |
| first seen, and the day of a count | the clock of your host | that the event was here at that time. Not that it was new: history brings old events today |

The first time at which an event was seen is not the time at which it was published. Only events that came live, on an open
connection, have a [delay](methods.md#delay), and it is as right as the two clocks.

## What the relays do not show

- **Private messages, gift wraps** and some other kinds: many relays give them only to their author or receiver, and answer a
  stranger as if they had none. "Not found" is then what the relay answered to this reader.
- **Private messages and other events that are encrypted whole** are stored without their content, unless you ask for it. Who
  wrote to whom, and when, is in the open part of some of them, and that is stored. A list can have some encrypted items, as
  a list of mutes: it is stored as it came, and nobody here can read these items.
- **A deletion** is a request. The event stays in your record with a mark, and each relay decides for itself. An event that
  is gone from a relay with no request can have been removed, lost or expired: the reason is known only when an event or a rule of the
  relay states it.
- **How an event came to a relay.** Clients send to many relays and some relays copy from others. The order in which it
  arrived here is not the way that it took.

## What your own settings leave out

- A kind that `kinds` in `[keep]` says is `"not kept"` is not stored, and its number is "not known", not 0. One stored
  `"without text"` cannot be found by the search. `./bigbrotr settings --kinds 4,30023` shows how these kinds are stored.
- What `[keep]` does not keep is not here, and each answer that it can touch says so: "Events written before 1 Oct 2026 are not
  kept". The statistics keep the counts of what was seen. With a wider `[keep]` the relays are asked again, and give what they
  still have; until then the time counts as not read.
- What you took out with `./bigbrotr remove`, a pubkey, an event or an import, is out of the counts too.
- **Imported events** came from another program. That a relay had one is the word of who made the file: the checks of a copy say "by
  an import".

## Two names of one relay

Many relays answer under more than one address. BigBrotr tests which addresses are one relay, and counts it once. The test can
be wrong, or not done yet, so the number of relays can change with no relay added or gone.

## What a relay states, and what was found

`./bigbrotr relay nos.lol --stated-and-found` has the two beside each other: what the relay says of itself, and what it did when it
was asked. Where they do not agree, nobody knows why: a fault, a full disk and a wrong clock look the same from here.

## So how do I say it?

Say what was measured, from where and when, and leave out what it might mean: "on the 1,482 relays that this installation read, 1,294
of them for the whole month, ...". No number here is a proof of censorship, of the quality of a relay or of the number of
people. [How to cite](cite.md) has the words that make a number one that others can check.
