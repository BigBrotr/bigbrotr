# Has a relay this event?

BigBrotr answers with one of four words, for one event, one relay and one moment. It never says "no" without a proof.

| Word | It means | The proof |
|---|---|---|
| `served` | the relay sent the event to this installation | how, when it was first seen, and in which session |
| `announced` | the relay named the id in a list of what it has, and never sent the event | the session of the list |
| `absent` | the relay did not have it at that time | a read that covered the time of the event, ended well and did not find it; or a later check that found it gone |
| `unknown` | nothing proves the one or the other | the reason, one of the five below |

The four counts add up to the relays that the installation collects.

## Why unknown

| Reason | It means |
|---|---|
| not asked | no read of the relay has covered the time of the event yet |
| refused | the relay refused to answer for that time |
| not provable | there was a read, but it cannot prove it: for example the kind is not collected, two answers of the relay do not agree, or the event is an old version, which a relay need not list |
| restricted kind | relays give this kind only to its author or its receiver, after a login, and this installation is neither |
| removed | you deleted that part of the data, or `keep` did |

**Restricted kinds** are private messages, gift wraps and some more. A relay that has one answers a stranger as if it had
none. So for these kinds BigBrotr never says `absent`.

## See the proofs

`./bigbrotr event note1… --relays --presence absent` lists the relays that did not have the event, each with the read that
proves it and its time. `--presence unknown` lists the others with their reason, and `--at 2026-11-30` asks for an earlier
moment.

`absent` is as old as its proof: "absent at the last check" means the last read, not this second.
