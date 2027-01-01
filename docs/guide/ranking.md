# The ranking and the numbers beside it

`./bigbrotr pubkeys --order rank` has the pubkeys in the order of a ranking by who follows whom, **seen from a few pubkeys that you
choose**, the *start pubkeys*. It is their opinion, and no measure of trust or worth: another start gives another order. Without
start pubkeys there is no ranking.

To turn it on, write them under `seeds`: [A ranking of the authors](setup.md#rank). It is made each night, from the follow lists
that are stored by then. How it is computed, step by step: [algorithm 1](https://bigbrotr.com/nip85/1).

Beside a pubkey stands the name that it gives itself. Nobody checked these names.

## Read a rank { #read-a-rank }

`./bigbrotr pubkey npub1… --rank` says it in three ways:

- **Place:** 1 is the closest to the start pubkeys.
- **Distance:** how many follows lead there. At 1 a start pubkey follows it.
- **On a scale of 100:** the number that goes out in [signed events](provider.md), and that clients show. Each step up is the same
  factor. In a graph of 6.7 million pubkeys with 10 start pubkeys, 10 more is about three times as close:

| Place | On a scale of 100 |
|---|---|
| 1 | 100 |
| 10 | 99 |
| 100 | 74 |
| 1,000 | 58 |
| 10,000 | 34 |
| 78,171 | 1 |
| all others | 0 |

So a 20 is no bad mark: nearly 99 of 100 pubkeys have 0. One with 0 can be new, or followed only by pubkeys far from the start.

**The floor** is the number of pubkeys with a score above that of one picked at random, about 1 in 80 there. Only these get an
event when you [publish](provider.md) the ranking.

An old follow list still counts: nobody knows whether its author would sign it again.

## From another pubkey

`./bigbrotr pubkey npub1… --rank --seen-from npub1…` gives the place of the first pubkey as the second one sees it, a start pubkey or
not, and how many follows lead there. It is an estimate: of the first hundred pubkeys 98 are the right ones, and a small
difference between two places says nothing.

## The counts beside it

None of these is in the rank. They count what is stored here.

| Number | It counts | Keep in mind |
|---|---|---|
| followers | the pubkeys whose newest follow list names it | programs and lists that follow everybody count too |
| new, no longer follow | the followers that came and went in 30 days | see below |
| mute lists | the pubkeys whose public mute list names it | a private mute is encrypted, and nobody sees it |
| reports | the pubkeys that reported it (kind 1984) | a report is a claim of its author |
| reactions, zaps | what others signed about it | those of programs count too |

## Follow history { #history }

A follow list replaces the one before it. BigBrotr keeps each version that it stored, so it can say from when to when one pubkey
followed another. Two limits:

- **Only the versions that were stored.** Relays keep the newest one. A list that came and went before you started is not here,
  so the past of a pubkey begins thin.
- **A time is `created_at`,** which the author writes.

An empty list by mistake of a client looks as if everybody was left on that day. Look at the next list before you say so.

The whole history is a table, to use with other tools: [The follow graph](graph.md).
