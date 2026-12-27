# EOSE does not mean that you have everything

<!-- summary: We asked 400 Nostr relays for one day of events. Of the 248 answers that we could check, 110 were cut, and nothing in them said so. How to see a cut, and how to read the rest. -->

On 27 December 2026 we asked 400 Nostr relays, taken at random, for one day of events. We could check 248 of the answers.
**110 of them (44 %) were not complete: the relay had more events for the same day, and its answer did not say so.**

A client that takes `EOSE` for the end of the data loses most of the day on such a relay. On the 42 relays where we then
read the whole day, the first answer held 19,066 of 105,549 events. The median relay gave 24 % of its day.

## What we asked

`EOSE` means "end of stored events". [NIP-01](https://github.com/nostr-protocol/nips/blob/master/01.md) uses it to mark the
point where a relay has sent what it had stored and begins to send what is new. It does not promise that the relay sent
all that it had.

To see the difference, one connection to each relay asked two questions:

```json
["REQ", "all",   {"since": 1798322221, "until": 1798408621}]
["REQ", "older", {"since": 1798322221, "until": <oldest second of the first answer>, "limit": 500}]
```

The end of the day was fixed ten minutes before the test, so new events could not disturb it. If the second answer has an
event that the first one did not have, the first one was cut.

| Of the 400 relays | |
|---|---:|
| no usable answer, or closed the connection | 9 |
| refused the question with `CLOSED` | 52 |
| sent `EOSE` and no event | 89 |
| sent events, but refused the second question | 2 |
| **complete** | **138** |
| **cut** | **110** |

A quiet relay is complete because it has little to send: 68 of the 138 complete answers had fewer than 100 events. Of the
177 relays that sent 100 events or more, 107 had cut the answer.

The cut can come early. 6 of the 110 answers went back less than two minutes, and 32 less than one hour.

## Asking for more does not help

We asked the same relays again with `"limit": 5000`. 97 of the 110 gave the same number of events as before.

The reason is a ceiling that the relay sets for itself, and it is a sensible one: without it a single question could make
a relay read its whole disk. In 72 of the 110 cut answers the ceiling was 500 events, the value in the
[configuration that strfry ships](https://github.com/hoytech/strfry/blob/master/strfry.conf). A relay can state its ceiling
as `max_limit` in its [NIP-11](https://github.com/nostr-protocol/nips/blob/master/11.md) document. 93 of the 110 did. But
for 23 of these 93 the answer was smaller than the number that they stated, so the document alone does not tell you
whether an answer is complete.

[NIP-67](https://github.com/nostr-protocol/nips/blob/master/67.md) gives relays a way to say it: a third element in
`EOSE`, `"finish"` or `"more"`. It is a draft. 8 of 391 relays sent it on the day of the test.

## How to read all of it

Ask again from the oldest second that you have, and stop only when a page is empty:

```python
import asyncio, json
import websockets

async def read_all(url, since, until):
    """Every event of the relay from `since` to `until`, by id."""
    events = {}
    async with websockets.connect(url, max_size=2**23) as ws:
        while until >= since:
            await ws.send(json.dumps(["REQ", "page", {"since": since, "until": until, "limit": 500}]))
            page = {}
            while (msg := json.loads(await asyncio.wait_for(ws.recv(), 30)))[0] != "EOSE":
                if msg[0] == "CLOSED":
                    raise RuntimeError(msg[2])          # refused is not empty
                if msg[0] == "EVENT":
                    page[msg[2]["id"]] = msg[2]
            if not page:
                return events                           # an empty page is the only end
            new = page.keys() - events.keys()
            events |= page
            oldest = min(e["created_at"] for e in page.values())
            until = oldest if new else until - 1        # the same second again, until it gives nothing new
    return events
```

Four details decide whether this works:

- **A short page is not the last page.** A program that asks for 500 and stops at 300 stops too early on a relay whose
  ceiling is 300.
- **The oldest second is asked again.** Several events can have the same `created_at`, and the cut can fall between them.
  `until` includes its own second, so take the oldest second as it is, and drop what you already have by its id.
- **`CLOSED` is a refusal, not an empty day.** 52 relays refused a question that names no kinds. 16 of them sent notes when
  we asked for kind 1.
- **One second can hold more events than a page.** Then `until` cannot get past it: the loop above goes on to the second
  before and loses the rest. Ask that second again for one group of kinds at a time, or use
  [NIP-77](https://github.com/nostr-protocol/nips/blob/master/77.md) where the relay has it.

Then write down what you asked and how it ended. "This relay does not have the note" is a fact only for a span of time that
you read to its end. For any other span the true answer is "not known".

The loop trusts the relay for one thing, the order: it expects the newest events first, as NIP-01 says. The code is short so
that it can be read here. It does not check signatures, and it asks without a pause: add both before you use it on relays
that are not yours.

## What this does not show

- The relays are a sample of those that answered us that evening: one address for each host, on the open internet, drawn
  from 1,157. Dead relays and relays on Tor are not in it.
- It is one day, one evening, and one network address. A relay can treat other visitors in another way.
- We read at most 30 pages of a relay. For 67 of the 110 the day was longer than that. They had given 47,436 events in the
  first answers, and 841,751 in 30 pages.
- One relay gave fewer events page by page than in one answer. It is counted as cut, and it is not in the 42.
- An answer that we call complete can still leave events out. A relay that hides a kind, or gives other events to other
  visitors, looks complete to this test.

## Do it yourself

The three scripts and the [results without the addresses of the relays](https://github.com/BigBrotr/bigbrotr/tree/dev/docs/blog/eose-is-not-the-end)
are in our repository. The test asks each relay up to three questions and takes about five minutes for 400 relays:

```sh
uv run eose.py relays.txt out.jsonl
uv run walk.py out.jsonl walk.jsonl
uv run hint.py relays.txt hint.jsonl
```

We build BigBrotr, a program that keeps the public events of Nostr with the relays that had them. It reads relays in this
way, and [its specification](https://github.com/BigBrotr/bigbrotr/blob/dev/docs/spec/collect.md#req-walk) has the cases that
do not fit here. If you find an error in the test, [open an issue](https://github.com/BigBrotr/bigbrotr/issues): we will
correct this page and say what changed.
