# One Nostr relay in three takes a note from a new key

<!-- summary: We sent a note from a new key to 800 Nostr relays. 241 took it. Who refuses, what a relay says before you write, and why a client must read each answer. -->

On 28 and 29 December 2026 we made a new key, wrote one note, and sent it to 400 Nostr relays. Then we did it again with
another key and 400 other relays. **241 of the 800 took the note. By our estimate that is one in three (32 %, give or take
3 points) of the 1,316 relays on the open internet that had answered a question from BigBrotr, our program that collects the
public events of Nostr.** Another list gives another share: 27 % in an earlier test.

So two in three of these relays did not take a plain note from a new key. The relays that a client offers to a new user are
not a random sample, and that user can see another share. A client that sends a note and does not read the answers tells
its user that the note is out when it may be nowhere.

## What we asked

One text note (kind 1), with no tags, no links and no proof of work. It said that it was a test and that its author would
ask for its deletion. For each relay:

1. Send the note, and wait 15 seconds for the `OK`. If the relay asks for a login
   ([NIP-42](https://github.com/nostr-protocol/nips/blob/master/42.md)), log in with the new key and send it once more.
2. If it took the note, ask for it by its id on a second connection, with no login.
3. Unless it refused the note, send a deletion request, and ask for the note again.

| Of the 800 relays | |
|---|---:|
| **took the note** | **241** |
| refused it | 542 |
| gave no answer to it | 12 |
| did not open the connection | 5 |

16 of the 241 said `duplicate:`, although we had not sent them the note before. Probably another relay had carried
it there, or two names lead to one database. They are counted as taken. Without them the estimate is 30 %.

## Most refusals are about who you are

We sorted the 542 refusals by the words in their text. It is a rough count.

| The text speaks of | Refusals |
|---|---:|
| a list of keys, a membership or a permission | 260 |
| the kind of the event | 85 |
| the owner: a personal or private relay | 35 |
| a web of trust | 28 |
| a payment | 15 |
| proof of work | 7 |
| something else | 96 |
| nothing: the text is empty | 16 |

About 340 of the 542 seem to be about the key: it is not on the list, not trusted yet, or has not paid. None of this is a
fault. A relay for a community, for one person or for one kind of event does its work when it refuses a stranger.

**A login almost never helped.** 96 relays answered `auth-required:`. 86 of them accepted the login of the new key, and then one
took the note. A login proves which key you have. It does not put the key on the list.

## What a relay says before you write

A relay can publish an information document
([NIP-11](https://github.com/nostr-protocol/nips/blob/master/11.md)). Its field `restricted_writes` says that some condition
must be met before the relay takes events. Where it is there, it is a good guide:

| `restricted_writes` | Relays | Took the note | Share |
|---|---:|---:|---:|
| `true` | 213 | 3 | 1 % |
| `false` | 120 | 94 | 78 % |
| not stated | 462 | 144 | 31 % |

None of the 20 relays with `payment_required: true` took it. But more than half of the relays do not state
`restricted_writes`, and for those the only way to know is to try.

If you run a relay, set this field: `true` if only some keys or some kinds can write, or if a note needs a payment or proof of
work, `false` if not. It costs one line and saves a new user a refusal. NIP-11 does not count normal spam filters, so a relay
with `false` can still refuse.

## The answer depends on where the list comes from

The first 400 relays are from the list that our own BigBrotr had one hour after it started from nothing. 39 % of them took
the note. The other 400 are relays that joined the list in the 15 hours after that. Of those, 21 % took it.

We think that the relays that people name most are found first, and that these are more often the open ones. The number at
the top gives each group its weight: 802 and 514 hosts. A longer list would probably give a lower number. So when you read
that some share of the relays is open, ask how the list was made.

The answers themselves are stable. On 13 December we sent a note from another new key, with another program, to 300 relays
of a list that relay monitors publish. 80 of them (27 %) took it. 141 of those 300 are also among the 800 here, and 140 gave
the same result.

## What a client can do

- **Read each `OK`, and show the result.** "Sent to 10 relays" and "taken by 3" are different facts, and the user needs the
  second one.
- **Take `duplicate:` as a success.** With `true` in front of it, the relay has the note.
- **For a new key, begin with relays that say `restricted_writes: false`.** Then check that they take the first note.
- **For a new key, do not expect a login to open a closed relay.** Log in when the relay asks, and send the note again: a
  key that the relay knows may get in this way. The answer after the login is the one that counts.
- **Show the text of a refusal.** It often says what to do, such as where to sign up. But do not build on its first word
  alone: 53 of the 542 refusals had no prefix from NIP-01 or NIP-42.

This is enough to know what happened to a note:

```python
import asyncio, json
import websockets

async def publish(url, event, wait=15):
    """True: the relay has the event. False: it refused. None: we do not know. And what it said."""
    try:
        async with websockets.connect(url, close_timeout=1) as ws:
            async with asyncio.timeout(wait):
                await ws.send(json.dumps(["EVENT", event]))
                async for raw in ws:
                    msg = json.loads(raw)
                    if isinstance(msg, list) and msg[:2] == ["OK", event["id"]]:    # not an AUTH, not another event
                        return msg[2] is True, msg[3] if len(msg) > 3 else ""
    except (OSError, ValueError, websockets.WebSocketException) as error:           # a TimeoutError is an OSError
        return None, type(error).__name__
    return None, "closed with no answer"
```

`None` is not `False`. The relay may have stored the note and lost the connection before its answer.

## What happened to the note

Of the 241 relays that took it, 231 gave it back to a reader with no login within 12 seconds. 7 said that they
had no such note, and 3 did not answer: an `OK` does not promise that everybody can read the note at once.

235 of the 241 accepted the deletion request. We can check the effect only on relays that had shown us the note: 225 of
these accepted the request. Two seconds later 222 of them no longer gave the note, and 3 still did. The request does nothing
about the copies that others made in the meantime.

## What this does not show

- It is one plain note, from one network address, at two times of day. A relay that filters by the text, the address or the hour
  can answer others in another way.
- The relays are hosts on the open internet where a question had worked shortly before, one address for each host. Relays on
  Tor are not in it. The margin of 3 points covers only the chance of the sample.
- The first 400 are from a list of 838 hosts. 802 of these were still in the list 15 hours later, so the first group has
  the weight of 802.
- Some hosts belong to one service, and each is counted.
- "Took the note" means that the relay said so. We did not check whether it still had the notes of others a day later.
- We asked with keys that nobody follows. A key with a history can pass a web of trust that a new one cannot.

## Do it yourself

The scripts and the results are in [our repository](https://github.com/BigBrotr/bigbrotr/tree/dev/docs/blog/one-relay-in-three).
The results have no addresses and no texts. Someone who asks the same relays again could still match some rows. `count.py`
prints the main numbers of this page from them.

```sh
python3 count.py results.csv              # the main numbers of this page
uv run write.py relays.txt out.jsonl      # the test on your own list, one address a line: 2 minutes for 400 relays
```

`write.py` publishes a real note from a key that it makes and does not keep, and asks for its deletion at the end. Please
do not run it again and again on relays that are not yours.

We build BigBrotr, a program that keeps the public events of Nostr together with the relays that had them. If you find an
error, [open an issue](https://github.com/BigBrotr/bigbrotr/issues): we will correct this page and say what changed.
