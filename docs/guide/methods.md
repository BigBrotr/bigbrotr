# How it is counted

Every number of `./bigbrotr statistics` has one block here. It begins with the definition that the program has, the same as in the
Guide of your installation (`./bigbrotr guide`), and goes on with what to read the number against.

[What one installation cannot know](not-known.md) holds for all of them. [How to cite](cite.md) one is a page of its own.

## Words that they share

| Word | It means |
|---|---|
| **the date of an event** | `created_at`: its author writes it, and can write any date. A day, a week (from Monday) and a month are in UTC |
| **as of** | the last day that is in the number, by the clock of this host. It is counted each night. A new installation counts the day that is still open, some minutes after its start and then again and again |
| **event** | one signed event, on however many relays it is, and also when a newer one replaced it, its author asked to delete it, or it expired |
| **copy** | one event on one relay |
| **pubkey** | the key that signs, and no person: one person can have many, and a program signs too |
| **no data** | not counted yet, or the kind is not kept. It is never 0 |

A month can still grow. Reading back brings old events for weeks, and each one counts in the month of its own date. The number of an
old month is small while few relays are read for it: [How many relays could have had it?](coverage.md)

## Events { #events }

<!-- meaning: events -->

Where fewer relays were read, fewer events were seen. `./bigbrotr kinds` has the same for each kind.

## Delay { #delay }

<!-- meaning: delay -->

Events that were read from the past have no delay, and neither have gift wraps: their date is false on purpose. It is as right as
the two clocks, that of the author and that of this host.

## Most cited events { #most-cited-events }

<!-- meaning: most-cited-events -->

So 10,000 replies of one pubkey are one. A reply cites the event that it answers, and not the whole thread. It is what the relays
gave on that day, and no recommendation.

## Zaps { #zaps }

<!-- meaning: zaps -->

BigBrotr does not ask the wallet server, so no amount here is proven to be paid. A receipt whose invoice states no amount counts
as 0 sats.

## Hours of the week { #hours-of-the-week }

<!-- meaning: hours-of-the-week -->

The hour is that of UTC, not that of the author. Programs that write at a fixed hour stand out here.

## Active pubkeys { #active-pubkeys }

<!-- meaning: active-pubkeys -->

A month is not the sum of its days: a pubkey that signed on ten days counts once.

## Returning pubkeys { #returning-pubkeys }

<!-- meaning: returning-pubkeys -->

The first event is the oldest one that was found here. While the past is still read, a pubkey can move to an earlier month.

## Most active pubkeys { #most-active-pubkeys }

<!-- meaning: most-active-pubkeys -->

Many of the first ones are programs. With `--kind 1` it is about notes alone.

## Followers { #followers }

<!-- meaning: followers -->

It is counted with the [ranking](ranking.md), so without start pubkeys there is none. Lists that follow everybody count too.

## Copies per event { #copies-per-event }

<!-- meaning: copies-per-event -->

"On one relay" is on one of the relays that this installation reads: another relay can have it too.

## Relays for most events { #relays-for-most-events }

<!-- meaning: relays-for-most-events -->

It says how few relays would do for a reader, and not that the others are of no use: they have the rest.

## Events in common { #events-in-common }

<!-- meaning: events-in-common -->

Look at both shares. The few events of a small relay are often all on a large one, and nobody copied anything. A relay whose past
was read in part looks smaller than it is.

## No longer found { #no-longer-found }

<!-- meaning: no-longer-found -->

What else is known is beside it, and is no proof of the reason. A relay that you do not read can still have the event.

## Deletion requests { #deletion-requests }

<!-- meaning: deletion-requests -->

The events stay in your record, with a mark. A relay need not delete: NIP-09 asks it to, and no more.

## Relays online { #relays-online }

<!-- meaning: relays-online -->

It is the view from one host. Another place on earth can reach what this one cannot.

## Relay lists { #relay-lists }

<!-- meaning: relay-lists -->

A list says where its author means to write, and not where the events are.

## Groups of relays { #groups-of-relays }

<!-- meaning: groups-of-relays -->

`./bigbrotr groups-of-relays` has it. It says how much would be harder to find without that company or country, not that it would be
gone. Behind a content network (CDN) the company is that of the network, and not that of the relay.
