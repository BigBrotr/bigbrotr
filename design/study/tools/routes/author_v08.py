"""The author page with the data of v0.8 (web.md#author): the third line of answer, "Asked to delete …", and the
block "Deletion requests and what followed". Both read `deletions` of the author document (q-143 of the statistics
plan: a read with a cap, the latest 20 requests of the key, their targets, and for each target what the relays did
after the request). The block says how many requests it counted.

The words: "not returned when asked", never "deleted from the relay"; "still served", never "ignored the deletion":
a relay may never have received the request. A target of a withheld kind is not named and not linked for an
anonymous reader, and it is in no count of the page.

File: author-deletions.html.
"""
import random
from datetime import datetime, timedelta

import sample as S
import web as W
from routes import author as AU
from routes import event as EV
from routes import events as E
from web import C, SEP, a, d, n

RELEASE = "0.8.0"                          # the deletion requests of an author arrive with the analytics of v0.8
ASKED, NOT_RETURNED, STILL_SERVED, UNKNOWN = 31, 22, 6, 3       # the events that the requests of 90 days name
assert NOT_RETURNED + STILL_SERVED + UNKNOWN == ASKED
DEL_ID = next(r[0] for r in E.ROWS if r[0].startswith("e83b5d1f"))     # the note of the event list that request 7a3e…9017 names
LAST_DAY = datetime(2026, 12, 8)
# the requests of the key, newest first: created_at, the number of targets (withheld kinds left out). The first eleven
# are of the last 90 days and name 31 events; the key has 14 kind 5 events in all.
DAYS_90 = [("2026-12-04 10:12", 3), ("2026-11-28 19:40", 1), ("2026-11-19 08:03", 2), ("2026-11-02 21:15", 1),
           ("2026-10-27 06:50", 4), ("2026-10-21 17:22", 3), ("2026-10-13 12:05", 2), ("2026-10-02 09:31", 5),
           ("2026-09-26 22:48", 3), ("2026-09-18 15:09", 4), ("2026-09-12 07:44", 3)]
DAYS_OLDER = [("2026-08-30 11:26", 2), ("2026-07-14 20:02", 1), ("2026-05-09 13:37", 3)]
assert sum(k for _, k in DAYS_90) == ASKED and len(DAYS_90) + len(DAYS_OLDER) == dict((k, c) for k, c, _ in AU.KINDS)[5]
SERVED_AT = {0, 2, 9, 14, 20, 27}          # the targets of the 90 days that a relay still served at the last check
UNKNOWN_AT = {6, 17, 29}                   # those where no relay could be asked after the request
assert len(SERVED_AT) == STILL_SERVED and len(UNKNOWN_AT) == UNKNOWN
WITHHELD_IN = 1                            # the second request also names one event of kind 4: a withheld kind


def _requests():
    """Each request with its targets: (event, kind, (relays that did not return it, the day of the last such answer),
    (relays that still served it, the day), relays where nothing is known)."""
    rnd = random.Random(5)
    out, i = [], 0
    for r, (at, k) in enumerate(DAYS_90 + DAYS_OLDER):
        day = datetime.strptime(at[:10], "%Y-%m-%d")
        targets = []
        for _ in range(k):
            after = min(LAST_DAY, day + timedelta(days=rnd.randint(1, 4)))
            gone = (rnd.randint(9, 27), f"{after:%Y-%m-%d}")
            served, unknown = (0, None), rnd.randint(0, 4)
            if i == 0:                      # the note of the event list: 19 relays, 3 relays, 2 relays (the event page says the same)
                gone, served, unknown = (19, "2026-12-06"), (3, "2026-12-08"), 2
            elif i in SERVED_AT:
                served = (rnd.randint(1, 3), f"{LAST_DAY - timedelta(days=rnd.randint(0, 1)):%Y-%m-%d}")
            elif i in UNKNOWN_AT:
                gone, unknown = (0, None), rnd.randint(8, 16)
            eid = DEL_ID if i == 0 else E.hid(f"del-target-{i}")
            targets.append((eid, 7 if i % 9 == 4 else 6 if i % 13 == 7 else 1, gone, served, unknown))
            i += 1
        out.append((EV.KIND5 if r == 0 else E.hid(f"kind5-{r}"), at + "Z", targets))
    return out


REQUESTS = _requests()
SHOWN = 4                                   # the requests over the fold; the earlier ones open with one click


def line_deletions():
    """Line 3 of the answer: what followed the deletion requests of the last 90 days, per event that they name."""
    return (W.provisional("q-143")
            + f"<p>{a('#deletions', 'Asked to delete')} {n(ASKED)} events in {d(90)} days: "
              f'<span class="nowrap">{n(NOT_RETURNED)} not returned at the last check</span>{SEP}'
              f'<span class="nowrap">{n(STILL_SERVED)} still served</span>{SEP}<span class="nowrap">{n(UNKNOWN)} unknown</span></p>')


def relays_cell(count, day):
    if not count:
        return n(0) + ' <span class="words">relays</span>'
    return f'{n(count)} <span class="words">relays</span><span class="under">the last on {W.day(day)}</span>'


COLS = [C("Target", "key"), C("Not returned when asked", "val", k="not returned when asked"),
        C("Still served", "val", k="still served"), C("Unknown", "val", k="unknown")]


def request_rows(requests, first=0, operator=False):
    rows = []
    for r, (req, at, targets) in enumerate(requests, first):
        held = WITHHELD_IN if r == 1 else 0
        k = len(targets) + held
        rows.append({"span": f"<b>Request</b> {E.short_link(req)} of {W.at(at)}{SEP}{n(k)} target{'s' if k != 1 else ''}",
                     "tdcls": "reqhead"})
        for eid, kind, (gone, gone_day), (served, served_day), unknown in targets:
            rows.append([f'{E.short_link(eid)} <span class="unit">kind</span> {a(f"/kinds/{kind}", d(kind))}',
                         relays_cell(gone, gone_day), relays_cell(served, served_day),
                         f'{n(unknown)} <span class="words">relays</span>'])
        if held and not operator:           # not named, not linked, in no count
            rows.append({"span": f"One more target, an event of a withheld kind: {S.WITHHELD_WORDS}.", "tdcls": "reqhead held"})
    return rows


def deletions_block(operator=False):
    earlier = len(REQUESTS) - SHOWN
    return W.provisional("q-143") + W.block(
        "deletions", "Deletion requests and what followed",
        W.say(f"The kind {d(5)} events of the author, and for each event that a request names: the relays that did not "
              "return it when they were asked after the request, the relays that still served it, and the relays where "
              "nothing is known. A relay may never have received the request.")
        + W.table(COLS, request_rows(REQUESTS[:SHOWN], operator=operator), size="mid")
        + W.fold(f"<span>The {n(earlier)} earlier requests</span>",
                 W.table(COLS, request_rows(REQUESTS[SHOWN:], SHOWN, operator), size="mid"))
        + W.cap(f"Counted: all {n(len(REQUESTS))} deletion requests of this key; the read takes at most the latest "
                f"{n(20)}. {n(len(DAYS_90))} of them are of the last {d(90)} days and name {n(ASKED)} events"
                + ("" if operator else f", {AU.LEFT_OUT}") + "."),
        aside=f"newest first{SEP}to {W.day(S.COMPLETE_TO)}", span=12,
        source=W.src(["bb.events_of(author, kinds)", "bb.sightings_of(id)", "bb.transition", "bb.spot_check"], json=f"{AU.JSON}?last=90d",
                     sql=f"SELECT id, created_at, tags\nFROM bb.events_of(author = '{S.PUBKEY}', kinds = [5, 62])\n"
                         "ORDER BY created_at DESC\nLIMIT 20;\n-- then, per target id: bb.presence_of(id, at) at the time of the request and now"))


def pages():
    return [AU.page("author-deletions.html",
                    "v0.8, an anonymous reader: the third line of answer and the block of the deletion requests",
                    lines_after=line_deletions(), after_spread=deletions_block())]
