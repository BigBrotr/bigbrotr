# How many relays could have had it?

"300 events are on no other relay" says nothing without a second number: how many other relays were read for that time. Look at it
before you use a count. `./bigbrotr installation` has it in one line:

```text
Read to the first event     1,211 relays  of 1,812
```

The other 601 relays are still read, or do not let themselves be read. A small count can be small for this reason alone.

## What is read whole

A read of a relay covers a range of time when it asked for every event of the range and got a complete answer. A read that the
relay refused, cut or left without an end covers nothing. So a new installation knows little of old months, and more each day as
it reads back.

| You want | Ask |
|---|---|
| one relay, by month: how far back it is read, and what is missing | `./bigbrotr relay nos.lol --read-back` |
| all relays, by month: which share of them is read | `./bigbrotr installation --read-by-month` |
| each stretch of time that was read, with its kinds | the view `bb.coverage(relay, with_auth)` in SQL |

A relay that is read to its first event can still have dropped older ones, and not say so.

## On no other relay

`./bigbrotr relay nos.lol` has the events of a relay that were found on no other one, and with `--copies` on how many others each
of its events is. Read it against the number of relays that were read for the same time:

- With nearly all of them read, the relay is really alone with these events.
- With few of them read, look again later.

"On no other relay" is never "nowhere else": a relay that you do not read can have the event.
