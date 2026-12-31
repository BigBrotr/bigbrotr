# How it is counted

Every number of `./bigbrotr stats` has one block here: what it counts, what to read it against, and what it leaves out. The
first sentence of a block is the definition that each answer carries with it, on the pages, in the API and with `-v`.

[What one installation cannot know](not-known.md) holds for all of them. [How to cite](cite.md) one is a page of its own.

## Words that they share

| Word | It means |
|---|---|
| **the date of an event** | `created_at`: its author writes it, and can write any date. A day, a week (from Monday) and a month are in UTC |
| **insert day** | the day on which the event reached this installation, by the clock of its host |
| `as of` | the last insert day that is in the number. A day is counted a short time after its end, so a new installation has its first numbers on its second day; before that the answer says when |
| **published** | every event that was stored, once each, also when it was replaced, deleted or expired later |
| **standing** | the events that count now: no newer version, no deletion, not expired |
| **author** | a key, and no person: one person can hold many, and a program signs too. The keys that sign one event and are never used again (group messages, kind 445, and gift wraps, kind 1059) are no authors in any count |
| **relays covered 1,294 of 1,482** | of the 1,482 relays that were read, 1,294 answered for at least 90 % of the month. The number is marked "low coverage" when these are under 80 % of the relays, or when they had under 80 % of the events of the three months before: it can be low because less was read |

A number that this installation cannot make is never 0. It is "not known", with the reason: the kind is not collected, the
month is not counted yet, no relay was asked again.

A month can still grow. History brings old events for weeks, and each one counts in the month of its own date.

## Events { #events }

<!-- meaning: stats.events -->

`./bigbrotr stats events`. An event counts once, however many relays had it. Read it against the relays covered of the month:
where fewer relays were read, fewer events were seen.

## Relays that had an event { #replication }

<!-- meaning: stats.replication -->

`./bigbrotr stats replication`. Three ways to count the relays of an event, with `--count-by`:

| Value | The relays that |
|---|---|
| `seen_at_any_time` | gave it, or named its id, at any time |
| `held_at_last_audit` | did so, less those where a later check found it gone |
| `content_groups` | did so, where relays with nearly the same events count as one |

Left out are the kinds that a relay gives only to their author or receiver, as private messages. "On one relay" is on one of the
relays that this installation reads: another relay can have it too.

## Authors { #authors }

<!-- meaning: stats.authors -->

`./bigbrotr stats authors`. The day, the week and the month are three counts. A month is not the sum of its days: a key that
signed on ten days counts once. For a month that has ended, `two_days` counts the keys with events on two days or more, which
leaves out the many that appear once.

## How the events are spread over the authors { #author-volume }

<!-- meaning: stats.author_volume -->

`./bigbrotr stats author-volume`. It has the share of the 10, the 100 and the 1,000 most active keys. The keys of two kinds do
not add up: one key can be in both. A month is counted after its end.

## The most cited events { #cited }

<!-- meaning: stats.cited -->

`./bigbrotr stats cited`. A key counts once for an event, a day and a way to refer to it (reply, quote, reaction, repost, zap), so
10,000 replies of one key are one. It is what the relays gave on that day, and no recommendation. With a
[ranking](ranking.md), it says beside each event how many of these authors are closer to your seeds than a key picked at random.

## The delay of an arrival { #delay }

<!-- meaning: stats.delay -->

`./bigbrotr stats delay`. Only events that came live count, so read it against `events_live` of `events`. A delay under zero is
an event with a date in the future. An hour or more is late, and has a word when the reason shows: `sync`, the relay sent many old
events in one minute; `backdated`, history had read that time already and the event was not there. Gift wraps are left out: their
date is random on purpose.

## Deletions that authors ask for { #deletions }

<!-- meaning: stats.deletions -->

`./bigbrotr stats deletions`. A request (kind 5) can name many events, and only those of its own author count. A request to vanish
(kind 62) names everything of its author. The events stay in the record, with a mark. Whether a relay did what was asked is
[another question](#deletion-compliance).

## Relays with the same events { #overlap }

<!-- meaning: stats.overlap -->

`./bigbrotr stats overlap`. For the 1,000 relays with the most events of a month. It has both ways: how much of A is on B, and how
much of B is on A. One way alone says little: the few events of a small relay are often all on a large one, and nobody copied
anything. A relay whose past was read in part looks smaller than it is: look at the coverage of both.

## One relay { #relay }

<!-- meaning: stats.relay -->

`./bigbrotr stats relay wss://nos.lol`. Its events by day and by kind, the month of the oldest one, the relays with
the same events, and those that were seen on no other relay: [How many relays could have had it?](coverage.md) says how to read that number.

## How an event spreads { #arrival-spread }

The time from the first live arrival of an event here to the last one from another relay, within 7 days, by the clock of the
host of this installation.

`./bigbrotr stats arrival-spread`. It is not how an event travels: the author can send it to ten relays at once, others send it
again, and some relays copy. The time grows with the number of relays, so events on 2 relays and on 50 stand in groups of
their own. An event counts 8 days after it came, and one that a single relay sent live does not count.

## What a relay says when it is asked by id { #spot-checks }

<!-- meaning: stats.spot_checks -->

`./bigbrotr stats spot-checks`. Two shares, never one:

- **Listed and not given:** the relay had the id in its list (NIP-77), and did not give the event.
- **Said to be absent, and given:** its answer had left the event out, and it gave it when asked by id. Most of these ids are
  gone, so a small share is what one expects.

A relay with fewer than 20 clear answers has no share. A refusal or a timeout is "not checkable", and in neither share.

## Whether relays do what authors delete { #deletion-compliance }

<!-- meaning: stats.deletion_compliance -->

`./bigbrotr stats deletion-compliance`. Only relays that gave the request themselves are in it: one that never got the request
cannot follow it. `told` counts the events that such a relay held then. Each is `still served`, `still announced`, `removed`, or not
known when nobody asked again. A relay need not delete: NIP-09 asks it to, and no more.

## Events that no relay has any more { #no-holder-left }

<!-- meaning: stats.no_holder_left -->

`./bigbrotr stats no-holder-left`. This installation saw an event on some relays. It asked **every one** of them again, and none has it
any more. Two cases are counted apart:

- `caused`: a reason is known on one of the relays. The author deleted it, a newer version came, it expired, or the relay keeps
  only recent events.
- `not_audited`: no reason is known, and one of the relays was not asked again. So nobody knows.

A relay that you do not collect from can still have the event: it never says that an event is gone from Nostr.

## Whose events are missing on a relay { #selective-absence }

<!-- meaning: stats.selective_absence -->

`./bigbrotr stats selective-absence`. An event is **expected** on a relay when three other relays have it, when the relay was
asked for that time, and when one of these two holds:

- Its author names the relay in a relay list, and does write to the other relays of that list.
- The relay gave the event to this installation before.

Relays that state a payment, an allow list or proof of work stand apart.

It cannot show censorship. The client may never have sent the event, and the relay may have a rule that it does not state.

## Whether a relay answers, and how fast { #relay-reach }

<!-- meaning: stats.relay_reach -->

`./bigbrotr stats relay-reach`. The share is the time in which it answered, of the time that a check judged. Time with no check, and
time in which the relay refused this installation, are in neither part and stand beside it. The two times are medians: to open
a connection, and to get the first answer. Compare only relays of one network: a way over Tor takes seconds more. With fewer than 5
checks there is no share.

It is the view from one host. Another place on earth has other times, and can reach what this one cannot.

## The relays as a whole, day by day { #relay-census }

<!-- meaning: stats.relay_census -->

`./bigbrotr stats relay-census`. With `--by software` or another fact, a share is of the relays of which the fact is known
(`counted`), not of all. Some facts are what the relay says of itself (software, NIPs, requirements), and others are what a
check found (country, certificate, whether a stranger can read). The shares of a fact with several values, as the NIPs, can be
more than 100 % together.

## Events that only one group of relays has { #one-group }

<!-- meaning: stats.one_group -->

`./bigbrotr stats one-group`. An example: the events of a month whose every relay is in one country. It says how much would be
harder to find without that country, not that it would be gone. An event on one relay alone is always in one group, and
`on_one_relay` has the number of these. Where the country of that relay is not known, the event is in `not_known`.

## The amounts of zaps { #zaps }

<!-- meaning: stats.zaps -->

`./bigbrotr stats zaps`. A receipt (kind 9735) is `invalid` when its invoice has no amount, or when the request in it cannot be read
or names another receiver or another amount. It is `repeated` when a receipt before it had the same invoice. Three more are counted apart, and are
in no sum and no median:

| Name | The receipt |
|---|---|
| `implausible` | is over 1,000,000 sats |
| `self` | is of a key that pays itself |
| `receiver_signed` | is signed by the key that gets the payment |

Anybody can sign a receipt for a payment that never was. BigBrotr does not ask the wallet server, so no amount here is proven to be
paid. The sender is what the receipt says, and an anonymous zap has none.

## The numbers of the first page over time { #summary }

<!-- meaning: stats.summary -->

`./bigbrotr stats summary`. After each day the numbers that the installation shows are written into a log that nobody changes later. So
what you read last month can be read again, beside what the same month says today. The difference is mostly what history brought
since; an import, a rebuild of a table, and two addresses that are found to be one relay change a month too.

## The ranking { #rank }

`./bigbrotr rank` is an opinion of the keys that you choose, and no statistic. It has [a page of its own](ranking.md).
