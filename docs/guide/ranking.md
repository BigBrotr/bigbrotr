# The ranking and the numbers beside it

`./bigbrotr rank` orders the keys of the network by who follows whom, **seen from a few keys that you choose**, the *seeds*. It
is their opinion, and no measure of trust or worth: other seeds give another order. With no seeds there is no ranking.

To turn it on, write your seeds: [A ranking of the authors](setup.md#rank). It is made once a day, from the follow lists that are
stored by then. In the browser it is the page `/rank`, with the name that each key gives itself. Nobody checked
these names. How it is computed, step by step: [algorithm 1](https://bigbrotr.com/nip85/1).

## Read a rank

A rank is a number from 0 to 100. 100 is the closest key to the seeds, and 0 is a key no closer than one picked at random. Each step up is
the same factor. In a graph of 6.7 million keys with 10 seeds, where 10 more is about three times as close:

| Place in the ranking | Rank |
|---|---|
| 1 | 100 |
| 10 | 99 |
| 100 | 74 |
| 1,000 | 58 |
| 10,000 | 34 |
| 78,171 | 1 |
| all others | 0 |

So a rank of 20 is no bad mark: nearly 99 of 100 keys have 0. A key with 0 can be new, or followed only by people far from the
seeds.

**The floor** is the number of keys with a score above that of a random key, about 1 in 80 there. Only these keys get an
assertion when you [publish](https://bigbrotr.com/nip85/1).

The head of the answer has the facts of the run: the seeds, the day, the number of keys and follows, and how many lists are older
than one year. An old list still counts: nobody knows whether its author would sign it again.

## From one key

`./bigbrotr rank --from npub1…` gives the order as one key sees it, a seed or not, at once:

<!-- meaning: rank_estimate -->

Of the first hundred keys 98 are the right ones. A difference of one rank says nothing.

## The counts beside it

| Number | It counts | Keep in mind |
|---|---|---|
| followers | the authors whose newest follow list names the key | bots and lists that follow everybody count too |
| gained, lost | the followers that came and went in the last 30 days | see below |
| mutes | the authors whose public mute list names the key | a private mute is encrypted, and nobody sees it |
| reports received | the reports (kind 1984) of others that name it | a report is a claim of its author |
| notes, replies, reactions | what the key signed, and the reactions of others to it | reactions of bots count |

These are counts of what is stored here, and none of them is in the rank.

## Follow history { #history }

A follow list replaces the one before it. BigBrotr keeps each version that it stored, so it can say from when to when a
key followed another. Two limits:

- **Only the versions that were stored.** Relays keep the newest one. A list that came and went before you started is not here,
  so the past of a key begins thin.
- **A time is `created_at`,** which the author writes.

An empty list by mistake of a client looks as if everybody was left on that day. Look at the next list before you say so.

The whole history is a table, to use with other tools: [The follow graph](graph.md).
