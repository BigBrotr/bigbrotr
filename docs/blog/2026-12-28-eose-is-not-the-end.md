# EOSE does not mean that you have everything

<!-- summary: We asked 400 Nostr relays for one day of events. Of the 248 answers that we could check, 116 were cut, and 113 of them gave no sign of it. How to see a cut, and how to read the rest. -->

On 27 December 2026 we asked 400 Nostr relays for one day of events. We could check 248 of the answers. **116 of them
(47 %) were not complete: the relay had more events for the same day. Three of the 116 say so. The other 113 gave no sign.**

A client that takes `EOSE` for the end of the data can lose most of the day on such a relay. For 42 of them we then read
the whole day: the first answers held 19,066 of 105,549 events, and the median relay had given 24 % of its day.

## What we asked

`EOSE` means "end of stored events". [NIP-01](https://github.com/nostr-protocol/nips/blob/master/01.md) uses it to mark the
point where a relay has sent what it had stored and begins to send what is new. It does not promise that the relay sent
all that it had. [NIP-67](https://github.com/nostr-protocol/nips/blob/master/67.md), a draft, describes the problem that
this makes for clients. We wanted to know how often it happens.

Each relay got two questions on one connection:

```json
["REQ", "all",   {"since": 1798322221, "until": 1798408621}]
["REQ", "older", {"since": 1798322221, "until": <oldest second of the first answer>, "limit": 500}]
```

If the second answer has events that the first one did not have, the first one was cut. The day ended ten minutes before
the test, so what was written during the test is not in it. An old event can still arrive late, but no cut rests on that:
the smallest one had 9 new events.

This misses a relay that sends its oldest events first. Six relays did that when the question had no `limit`. We found them
with a third question, `"limit": 5000`, which gave hundreds of other events. They are counted as cut.

| Of the 400 relays | |
|---|---:|
| no usable answer | 9 |
| refused the question with `CLOSED` | 52 |
| sent `EOSE` and no event | 89 |
| sent events, but refused the second question | 2 |
| **complete** | **132** |
| **cut** | **116** |

A quiet relay is complete because it has little to send: 68 of the 132 complete answers had fewer than 100 events. Of the
177 relays that sent 100 events or more, 113 had cut the answer.

## Asking for more seldom helps

The rest of the numbers are about the 110 relays that the second question found. With `"limit": 5000`, 97 of them gave the
same number of events as before, 10 gave more, 2 refused, and 1 gave fewer.

The reason is a ceiling that the relay sets for itself, and it is a sensible one: without it, a single question could make a
relay read its whole disk. 72 of the 110 answers had exactly 500 events, the ceiling in the
[configuration that strfry ships](https://github.com/hoytech/strfry/blob/master/strfry.conf).

A relay can state its ceiling in its [NIP-11](https://github.com/nostr-protocol/nips/blob/master/11.md) document:
`max_limit`, and `default_limit` for a question without a `limit`. 93 of the 110 stated a `max_limit`. For 16 of them the
answer was smaller than any limit that they stated, so the document alone does not tell you whether an answer is complete.

NIP-67 gives the relay a way to tell you: a list of hints as a third element of `EOSE`, with `"finish"` or `"more"` in it.
We asked for it in a question of its own: of the 391 relays that ended their answer
with `EOSE`, 8 sent such a list.

## How to read all of it

Ask again from the oldest second that you have, until a page is empty:

```python
import asyncio, json
import websockets

async def read_all(url, since, until):
    """The events of the relay from `since` to `until`, by id."""
    events, n = {}, 0
    async with websockets.connect(url, max_size=2**23) as ws:
        while until >= since:
            n += 1
            sub = f"page{n}"                            # a new name for each page
            await ws.send(json.dumps(["REQ", sub, {"since": since, "until": until, "limit": 500}]))
            page = {}
            while True:
                msg = json.loads(await asyncio.wait_for(ws.recv(), 30))
                if msg[1] != sub:
                    continue                            # a late event of the page before, or a NOTICE
                if msg[0] == "EOSE":
                    break
                if msg[0] == "CLOSED":
                    raise RuntimeError(msg)             # refused is not empty
                page[msg[2]["id"]] = msg[2]
            await ws.send(json.dumps(["CLOSE", sub]))
            if not page:
                break                                   # nothing older
            new = page.keys() - events.keys()
            events |= page
            oldest = min(e["created_at"] for e in page.values())
            until = oldest if new else until - 1        # the same second again, until it gives nothing new
    return events
```

These details decide whether it works:

- **A short page is not the last page.** A program that asks for 500 and stops at 300 stops too early on a relay whose
  ceiling is 300.
- **The oldest second is asked again.** Several events can have the same `created_at`, and the cut can fall between them.
  `until` includes its own second, so take the oldest second as it is, and drop what you already have by its id.
- **Each question has a `limit`.** NIP-01 says that the newest events come first when there is one. Without it, six relays
  began with the oldest.
- **Each page has its own name.** A subscription stays open after `EOSE`. An old event that arrives then would land in the
  next page and move `until` too far back.
- **`CLOSED` is a refusal, not an empty day.** 52 relays refused a question that names no kinds. 16 of them sent notes when
  we asked for kind 1.
- **One second can hold more events than a page.** Then the loop reads one page of that second, goes on to the second
  before, and loses the rest. Ask that second again for a few kinds at a time. Where the relay has
  [NIP-77](https://github.com/nostr-protocol/nips/blob/master/77.md), it can list the ids, and you ask for the events by id.

Then write down what you asked and how it ended. "This relay does not have the note" is a fact only for a span of time that
you read to its end. For any other span the true answer is "not known".

The code is short so that it can be read here. Before you use it on relays that are not yours, add a check of the
signatures, a pause between the pages, and a limit for the time of a whole page: a relay that keeps sending and never sends
`EOSE` would hold it for ever.

## What this does not show

- The relays are a random sample of the 1,157 hosts on the open internet that our own BigBrotr was connected to that
  evening, one address for each host. Dead relays and relays on Tor are not in it. Some hosts seem to serve the same
  database, and each is counted.
- It is one day, one evening, and one network address. A relay can treat other visitors in another way.
- We read at most 30 pages of a relay, so the 42 are days that fit in 30 pages. For the other 67 the
  difference is larger: they gave 47,436 events in the first answers, and 841,751 in 30 pages.
- On one relay this way of reading fails: it gave 993 events in one answer and 508 page by page. We do not know why. It is
  counted as cut, and it is not in the 42.
- An answer that we call complete can still leave events out. A relay that hides a kind, or gives other events to other
  visitors, looks complete to this test.
- The hint of NIP-67 was asked with a question of its own, so "gave no sign" rests on that question.

## Do it yourself

The scripts and the results are in [our repository](https://github.com/BigBrotr/bigbrotr/tree/dev/docs/blog/eose-is-not-the-end).
The results have no addresses, and rare software names and limits are replaced by `other`. Someone who asks the same relays
again could still match some rows. `count.py` prints the main numbers of this page from them.

```sh
python3 count.py results.csv            # the main numbers of this page
uv run eose.py relays.txt out.jsonl     # the test on your own list, one address a line: 5 minutes for 400 relays
uv run walk.py out.jsonl walk.jsonl     # the whole day of the relays that cut it, at most 30 pages each
uv run hint.py relays.txt hint.jsonl    # who sends the hint of NIP-67
```

We build BigBrotr, a program that keeps the public events of Nostr together with the relays that had them. It reads relays
in this way, and [its specification](https://github.com/BigBrotr/bigbrotr/blob/dev/docs/spec/collect.md#req-walk) has the
cases that do not fit here. If you find an error, [open an issue](https://github.com/BigBrotr/bigbrotr/issues): we will
correct this page and say what changed.
