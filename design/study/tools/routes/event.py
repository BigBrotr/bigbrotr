"""Event page (`/events/{id}`): one event, whether it is where its author writes, which relays had it, when each
one first had it, with which proof, and whether a relay stopped serving it (web.md#event).

Files: event.html (a token holder, store full), event-absent.html and event-unknown.html (the two lists behind
the presence counts), event-address.html (an naddr: the current version), event-replaced.html (an older
version opened by its id), event-lean.html (kind stored lean), event-unrecorded.html (provenance off for the
insert period), event-deleted-public.html (an anonymous visitor in public mode, a deleted event),
event-index-incomplete.html (503 index-incomplete), event-not-found.html (404 not-found).
"""
import pathlib
import hashlib
import json
import re
from datetime import datetime, timedelta, timezone

import sample as S
import web as W
from web import C, SEP, a, d, n, q

UTC = timezone.utc
CREATED = datetime.fromtimestamp(S.CREATED_AT, UTC)            # 2026-11-28 14:03:11
P = S.PRESENCE
EV_PATH = f"/events/{S.EID}"
EV_JSON = f"/v1/events/{S.EID}"
SHORT = f"{S.EID[:4]}…{S.EID[-4:]}"
NPUB_SHORT = f"{S.NPUB[:17]}…{S.NPUB[-7:]}"
AUTHOR = f"/authors/{S.NPUB}"


def stamp(dt, ms=True):
    """2026-11-28 14:03:11.412Z: the form of web.md#conventions."""
    s = dt.strftime("%Y-%m-%d %H:%M:%S") + (f".{dt.microsecond // 1000:03d}" if ms else "") + "Z"
    return W.at(s)


def t(s):
    return datetime.strptime(s, "%Y-%m-%d %H:%M:%S.%f").replace(tzinfo=UTC)


# ---------------------------------------------------------------- the sightings of the example event
# (host, method, first seen, session). Ordered as the API orders them: first seen, then relay URL.
LIVE = [("relay.damus.io", "2026-11-28 14:03:11.412", 81204331),
        ("relay.snort.social", "2026-11-28 14:03:11.902", 81204352),   # stopped serving it: absent now
        ("nos.lol", "2026-11-28 14:03:12.030", 81204388),
        ("relay.primal.net", "2026-11-28 14:03:12.322", 81204402),
        ("nostr.wine", "2026-11-28 14:03:13.705", 81204519),
        ("eden.nostr.land", "2026-11-28 14:03:15.118", 81204577),
        ("relay.nostr.band", "2026-11-28 14:03:17.507", 81204603),
        (S.ONION, "2026-11-28 14:03:23.900", 81204640),
        ("nostr.bitcoiner.social", "2026-11-28 14:04:52.300", 81204713),
        ("relay.nostr.net", "2026-11-28 17:15:23.600", 81266001)]
REQ = [("relay.nostr.bg", "2026-11-28 17:05:02.118", 81266012),        # first_seen_ms 1795885502118
       ("nostr.mom", "2026-11-28 18:02:40.551", 81268410),
       ("purplepag.es", "2026-11-28 19:44:09.020", 81270233),
       ("nostr-pub.wellorder.net", "2026-11-28 21:10:55.731", 81272904),
       ("relay.nostrati.com", "2026-11-29 02:31:18.264", 81281177),
       ("nostr.fmt.wiz.biz", "2026-11-29 04:12:03.880", 81283512),
       ("relay.mostr.pub", "2026-11-29 07:55:41.102", 81288040),
       ("nostr.land", "2026-11-29 09:20:16.447", 81290311),
       ("relayable.org", "2026-11-29 12:03:52.906", 81294127),
       ("nostr21.com", "2026-11-29 15:47:30.315", 81299872),
       ("relay.0xchat.com", "2026-11-29 20:18:04.660", 81306615),
       ("nostr.lu.ke", "2026-11-30 01:09:27.093", 81313406),
       ("atlas.nostr.land", "2026-11-30 06:41:58.578", 81321190),
       ("nostr.zebedee.cloud", "2026-11-30 11:26:13.209", 81328044),
       ("relay.current.fyi", "2026-11-30 14:52:36.744", 81333501)]
NEG = [("nostr.oxtr.dev", "2026-11-30 18:01:44.530", 81402118),
       ("offchain.pub", "2026-12-01 03:27:10.115", 81410622)]
STOPPED = "relay.snort.social"
GONE_AT = "2026-12-02 15:10:00.000"
GONE_SESSION = 81630044
assert len(LIVE) - 1 + len(REQ) == P["served"] and len(NEG) == P["announced"]
assert len(LIVE) + len(REQ) + len(NEG) == 27          # sightings.rows of the event document


def session(sid):
    """A session id in the form of web.md#event: #81,204,331."""
    return d("#" + W.fmt.count(sid))


def url_of(host):
    return host if "://" in host else "wss://" + host


def rows_of_sightings():
    """The 26 served and announced relays by first seen. The relay that stopped serving it is absent now: it is in the
    block "Stopped serving it", with its first sighting, the gone row and the cause (web.md#event)."""
    rows = [(h, "served", "live", t(f), s) for h, f, s in LIVE if h != STOPPED]
    rows += [(h, "served", "req", t(f), s) for h, f, s in REQ]
    rows += [(h, "announced", "neg", t(f), s) for h, f, s in NEG]
    rows.sort(key=lambda r: (r[3], url_of(r[0])))
    return rows


def delay_words(method, first, created=CREATED):
    """The column "after created_at": a delay only for live; history methods say what found it (web.md#event)."""
    if method == "live":
        s = (first - created).total_seconds()
        if s < 2:
            return q("< 2", "s")
        if s < 60:
            return q(f"{s:.1f}", "s")
        m, sec = divmod(round(s), 60)
        if m < 60:
            return q(m, "min") + " " + q(sec, "s")
        h, m = divmod(m, 60)
        return q(h, "h") + " " + q(m, "min")
    return {"req": '<span class="nowrap">found by history</span>',
            "neg": '<span class="nowrap">listed by NIP-77</span>'}[method]


# ---------------------------------------------------------------- the timeline: live sightings only
TIMELINE = {
    "presence": True, "origin": "created", "created_at": CREATED, "first_seen": t(LIVE[0][1]),
    "rows": [(h if h != S.ONION else h, "absent" if h == STOPPED else "served", "live",
              round((t(f) - CREATED).total_seconds(), 3),
              None) for h, f, s in LIVE],
    "caption": f"Only the {len(LIVE)} live sightings: their time is the arrival at this host. The {len(REQ)} req and "
               f"{len(NEG)} neg sightings are in the table below as “found by history” and “listed by "
               f"NIP-77”: their time says when BigBrotr asked, not when a client sent the event. `{STOPPED}` served it "
               "live, then stopped: it is under “Stopped serving it”, not in the table.",
}
CHARTS = {
    "event-timeline": {"form": "arrival", "src": ["bb.sightings_of(id)"], "api": "event-timeline", "asof": S.AS_OF,
                       "data": TIMELINE},
}
API = {
    "event-timeline": (f"/v1/events/{S.EID}/sightings",
                       f"SELECT relay_url, first_seen, delay_ms\nFROM bb.sightings_of(id = '{S.EID}')\n"
                       "WHERE method = 'live'\nORDER BY first_seen;"),
}


# ---------------------------------------------------------------- parts of the page
# ---------------------------------------------------------------- NIP-19: the bech32 forms of the made-up ids
_CH = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"


def _polymod(v):
    g, c = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3], 1
    for x in v:
        b, c = c >> 25, (c & 0x1ffffff) << 5 ^ x
        for i in range(5):
            c ^= g[i] if (b >> i) & 1 else 0
    return c


def bech32(hrp, data):
    acc = bits = 0
    five = []
    for byte in data:
        acc, bits = (acc << 8) | byte, bits + 8
        while bits >= 5:
            bits -= 5
            five.append((acc >> bits) & 31)
    if bits:
        five.append((acc << (5 - bits)) & 31)
    ex = [ord(x) >> 5 for x in hrp] + [0] + [ord(x) & 31 for x in hrp]
    pm = _polymod(ex + five + [0] * 6) ^ 1
    return hrp + "1" + "".join(_CH[x] for x in five + [(pm >> 5 * (5 - i)) & 31 for i in range(6)])


def note1(eid):
    return bech32("note", bytes.fromhex(eid))


def npub1(pubkey):
    return bech32("npub", bytes.fromhex(pubkey))


def naddr1(kind, pubkey, dtag):
    """NIP-19 TLV: 0 the d tag, 2 the author, 3 the kind (4 bytes, big endian)."""
    dd = dtag.encode()
    tlv = bytes([0, len(dd)]) + dd + bytes([2, 32]) + bytes.fromhex(pubkey) + bytes([3, 4]) + kind.to_bytes(4, "big")
    return bech32("naddr", tlv)


def sig_of(eid):
    """A made-up signature: 128 hex characters from the id, so no two events share one."""
    return hashlib.sha512(bytes.fromhex(eid)).hexdigest()


def break_ways(html, value):
    """A command in "Ways forward" with a long id: the id breaks only at its middle, so no char stays alone."""
    h = len(value) // 2
    return html.replace(value, f"{value[:h]}<wbr>{value[h:]}", 1)


def nothing(words):
    """Looked, found none: the ring (not unknown)."""
    return f'<span class="state none w">{W.signs.state_sign("none")}{words}</span>'


def avatar(pubkey, size=24):
    """The avatar is generated from the pubkey: no remote image (web.md#event). A 5 by 5 mirror of its bits."""
    bits = bin(int(hashlib.blake2s(bytes.fromhex(pubkey)).hexdigest(), 16))[2:].zfill(256)
    cells = []
    for y in range(5):
        for x in range(3):
            if bits[y * 3 + x] == "1":
                cells.append(f'<rect x="{x}" y="{y}" width="1" height="1"/>')
                if x < 2:
                    cells.append(f'<rect x="{4 - x}" y="{y}" width="1" height="1"/>')
    return (f'<svg class="avatar" viewBox="0 0 5 5" width="{size}" height="{size}" aria-hidden="true">'
            f'{"".join(cells)}</svg>')


def author_line(name=S.NAME, npub=S.NPUB, nip05=S.NIP05, pubkey=S.PUBKEY):
    npub_s = f"{npub[:17]}…{npub[-7:]}"
    parts = [f'<b class="d">{W.esc(name)}</b>' if name else '<span class="muted">no profile stored</span>',
             f'<a href="{W.href("/authors/" + npub)}"><span class="d" title="{npub}">{npub_s}</span></a>']
    if nip05:
        parts.append(f'<span class="d">{W.esc(nip05)}</span> <span class="muted">(NIP-05 not checked)</span>')
    return f'<p class="author-line">{avatar(pubkey)}<span>{SEP.join(parts)}</span></p>'


def presence_line(p, at_words, path=EV_PATH):
    """The presence line in words, with its denominator and its instant (web.md#event, api.md#presence). A reason
    with 0 relays is not printed; the parts add up to the denominator."""
    r = p["unknown_by_reason"]
    words = [W.lens("presence", "served", "served by", True) + "&nbsp;" + n(p["served"]),
             W.lens("presence", "announced", "announced by", True) + "&nbsp;" + n(p["announced"]),
             a(path + "?presence=absent", W.lens("presence", "absent", "absent at the last check on", True) + "&nbsp;" + n(p["absent"]))]
    # web.md#event: "not asked 230 · unknown: refused 14 · cannot be proved 8": "unknown:" once, before the first reason
    if r["not_asked"]:
        words.append(a(path + "?presence=unknown", W.lens("presence", "unknown", "not asked", True) + "&nbsp;" + n(r["not_asked"])))
    first = True
    for k, w in [("refused", "refused"), ("not_provable", "cannot be proved"), ("restricted_kind", "restricted kind"),
                 ("removed", "removed here")]:
        if r[k]:
            words.append(a(path + "?presence=unknown",
                           W.lens("presence", "unknown", ("unknown: " if first else "") + w, True) + "&nbsp;" + n(r[k])))
            first = False
    # each part (lens, words, count) is one piece: a line breaks only between parts
    return (f"Of {n(p['relays'])} collected relays, at {at_words}: " + SEP.join(f'<span class="nowrap">{w}</span>' for w in words) + ".")


def title_of(kind_words, eid, json_path, note=None, level="full", checks=True, extra=None):
    sub = [kind_words]
    if checks and level == "full":
        sub += [W.lens("check_status", "ok", "id recomputed", True), W.lens("check_status", "ok", "signature verified", True)]
    elif checks:            # lean, meta: the stored row no longer gives the id; both were verified on the full event
        sub += [W.lens("check_status", "ok", "id and signature verified at admission", True)]
    sub.append(f"level {d(level)}")
    if note:
        sub.append(f'<span class="d" title="{note}">{note[:14]}…{note[-9:]}</span>')
    sub += extra or []
    return W.title("Event", W.ident(eid), json=json_path, sub=sub)


def facts_block(rows, eid, span=5, level_words="every field is stored"):
    src = W.src(["bb.event_by_id(id)"], json=f"/v1/events/{eid}",
                sql=f"SELECT id, pubkey, kind, created_at, level, ins, deleted, expired, vanished\n"
                    f"FROM bb.event_by_id(id = '{eid}');")
    return W.block("facts", "Event", W.facts(rows), aside="as stored", source=src, span=span)


def tags_table(tags):
    rows = []
    for i, tg in enumerate(tags):
        # a 64-hex value (an id, a key) breaks 32/32 as every full id does
        vals = "".join(f"<span>{W.ident(v) if len(v) == 64 and all(c in '0123456789abcdef' for c in v) else (W.esc(v) if v else '\"\"<span class=\"unit\">&nbsp;empty</span>')}</span>"
                       for v in tg[1:])
        rows.append(f'<tr><td class="idx">{i}</td><td>{W.esc(tg[0])}</td><td class="wrap vals">{vals}</td></tr>')
    return ('<table class="tbl dense tags"><thead><tr><th class="idx">#</th><th class="tn">Name</th><th>Values</th></tr>'
            f'</thead><tbody>{"".join(rows)}</tbody></table>')


def content_html(text):
    """Content is plain escaped text; a URL stays text and is not followed (web.md#event)."""
    out = []
    for word in text.split(" "):
        if word.startswith("https://") or word.startswith("http://"):
            out.append(f'<span class="ln">{W.esc(word)}</span>')
        else:
            out.append(W.esc(word))
    return " ".join(out)


def event_json(ev):
    """The event as JSON text, two spaces of indent; a tag stays on one line, as Nostr tools print it."""
    body = json.dumps(ev, indent=2, ensure_ascii=False)
    return body.replace('[\n      "', '["').replace('",\n      "', '", "').replace('"\n    ]', '"]')


def signed_block(ev, words, not_kept=None):
    """The event exactly as stored, as escaped JSON text. One click selects it whole: the copy needs no script."""
    body = event_json(ev)
    nk = f'<p class="say">Not kept: {not_kept}</p>' if not_kept else ""
    return W.block("signed", "Signed event", nk + f'<pre class="code signed" data-check-skip="fonts">{W.esc(body)}</pre>'
                   + W.cap("Copy: one click selects the whole event."),
                   aside=words, source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{ev['id']}",
                                             sql=f"SELECT id, pubkey, created_at, kind, tags, content, sig\n"
                                                 f"FROM bb.event_by_id(id = '{ev['id']}');"))


# ---------------------------------------------------------------- the example event, whole
CONTENT = ("Ran the relay overlap numbers again on last month. Most notes are on five relays or fewer, and the three "
           "largest relays hold about half of them.\n\nMethod and SQL: https://example.org/notes/relay-overlap-2026-11")
EVENT = {"id": S.EID, "pubkey": S.PUBKEY, "created_at": S.CREATED_AT, "kind": 1,
         "tags": [["t", "nostr"], ["t", "relays"]], "content": CONTENT, "sig": S.SIG}
WRITE = [("wss://relay.damus.io", "served", f"first seen {W.at('2026-11-28 14:03:11.412Z')}, <code>live</code>"),
         ("wss://nos.lol", "served", f"first seen {W.at('2026-11-28 14:03:12.030Z')}, <code>live</code>"),
         ("wss://relay.primal.net", "served", f"first seen {W.at('2026-11-28 14:03:12.322Z')}, <code>live</code>"),
         ("wss://nostr.example.org", "absent", f"absent as of {W.at('2026-12-01 06:14Z')}: <code>req</code> session "
          f"{d('#81,377,950')} covered {d('14:03:11Z')} and ended <code>ok</code>")]
AT_WORDS = stamp(S.AS_OF, ms=False)


def answer(lines, source):
    return '<section class="answer" aria-label="The answer in short">' + "".join(lines) + source + "</section>"


def event_answer():
    first = (f'<p class="first">On {n(3)} of the author’s {n(4)} write relays '
             f'<span class="aside-w">(their kind {d(10002)} of {W.day("2026-10-01")}, the list of that time stored here)</span>'
             f'{SEP}{W.lens("presence", "absent", "absent", True)} as of {W.day("2026-12-01")} on {n(1)}: '
             f'{W.relay("wss://nostr.example.org")}</p>')
    pres = f"<p>{presence_line(P, AT_WORDS)}</p>"
    third = (f"<p>{q('< 2', 's')} first live sighting after <code>created_at</code>{SEP}"
             f"{n(P['stopped'])} relay stopped serving it (no cause in the record){SEP}"
             f"cited by {a('/events?kinds=1&%23e=' + S.EID, n(14) + '&nbsp;notes')}{SEP}"
             f"reactions {a('/events?kinds=7&%23e=' + S.EID, n(31))}{SEP}reposts {a('/events?kinds=6,16&%23e=' + S.EID, n(3))}"
             f"{SEP}zaps {a('/events?kinds=9735&%23e=' + S.EID, n(2))}</p>")
    src = W.src(["bb.presence_of(id, at)", "bb.write_relay_span"], json=EV_JSON,
                sql=f"SELECT presence, reason, count() AS relays\nFROM bb.presence_of(id = '{S.EID}', at = now())\n"
                    "GROUP BY presence, reason;")
    return answer([first, pres, third], src)


def event_facts(eid=S.EID, kind="1 <span class=\"unit\">text note</span>", created=S.CREATED_AT, level="full",
                level_words="every field is stored", marks_words="not deleted · not expired · not vanished · current version",
                ins="2026-11-28", provenance="all", note=S.NOTE):
    cdt = datetime.fromtimestamp(created, UTC)
    note = note or note1(eid)
    rows = [("id", W.ident(eid)), ("bech32", f'<span class="d">{W.fmt.ident(note, 32)}</span>'),
            ("author", f'<a href="{W.href(AUTHOR)}"><span class="d">{W.fmt.ident(S.NPUB, 32)}</span></a>'),
            ("kind", d(kind)), ("<code>created_at</code>", stamp(cdt, ms=False), f"{d(created)} in the event"),
            ("level", d(level), level_words),
            ("id check", W.lens("check_status", "ok", "recomputed, matches", True) if level == "full"
             else W.lens("check_status", "ok", "verified at admission", True),
             None if level == "full" else "on the full event; the stored row no longer gives the id"),
            ("signature", W.lens("check_status", "ok", "verified", True), "at admission, on the full event"),
            ("marks", marks_words.replace(" · ", SEP), None, True),
            ("insert day", W.day(ins)), ("provenance", d(provenance), "sightings recorded for this insert day")]
    return rows


def content_block(text, meta, span=7, aside=None, eid=None):
    body = author_line() + f'<div class="content" data-check-skip="fonts">{content_html(text)}</div>' + meta
    return W.block("content", "Content", body, aside=aside or f"plain text{SEP}links not followed", span=span,
                   source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{eid}" if eid else EV_JSON,
                                sql=f"SELECT content, tags FROM bb.event_by_id(id = '{eid or S.EID}');"))


def _nw(s):
    return f'<span class="nowrap">{s}</span>'      # a word and its time stay on one line; the list breaks after a comma


LATER = {"nostr.wine": f"{_nw(d('gone') + ' ' + W.at('2026-12-03 09:00Z'))}, {_nw(d('back') + ' ' + W.at('2026-12-04 11:20Z'))}",
         STOPPED: f"{_nw(d('gone') + ' ' + W.at('2026-12-02 15:10Z'))}, <code>unexplained</code>"}


def sightings_table(rows, later=LATER, created=CREATED):
    cols = [C("Relay", "key"), C("Presence", "state", r=True), C("Method", "val"), C("First seen", "time"),
            C("After <code>created_at</code>", "words", k="after created_at"), C("Later", "words"), C("Session", "num")]
    out = []
    for h, pres, method, first, sess in rows:
        url = url_of(h)
        # the row id is the whole host, so that each row has its own and a link can name it: event.html#s-nos.lol
        out.append({"id": "s-" + re.sub(r"[^a-z0-9.-]", "-", h.split("://")[-1].lower()),
                    "cells": [W.relay(url), W.lens("presence", pres), d(method), stamp(first), delay_words(method, first, created),
                              later.get(h, "–"), session(sess)]})
    return W.table(cols, out, size="wide")


def holding_now(served, announced):
    """The heading of the sightings: the relays that hold the event now. A relay that stopped serving it is in its own
    block; with it, the count is the "seen holding at any time" of the replication statistic."""
    return f"Holding it now: {n(served + announced)} relays{SEP}served {n(served)}{SEP}announced {n(announced)}"


def provenance_group():
    rows = rows_of_sightings()
    timeline = W.block("timeline", "Provenance timeline", W.chart("event-timeline"),
                       aside=f"x: time after <code>created_at</code>, log scale{SEP}live sightings", h=3)
    seen = W.block(
        "seen", holding_now(P['served'], P['announced']),
        sightings_table(rows)
        + f'<p class="more">{a(EV_PATH + "?presence=absent", f"Absent at the last check: {n(P["absent"])} relays")}'
          f"{SEP}list them with their proofs</p>"
        + f'<p class="more">{a(EV_PATH + "?presence=unknown", f"Unknown: {n(P["unknown"])} relays")}'
          f"{SEP}list them with the reason</p>",
        aside=f"first seen per relay and method{SEP}ordered by first seen", h=3,
        source=W.src(["bb.sightings_of(id)", "bb.presence_of(id, at)"], json=f"{EV_JSON}/sightings",
                     sql=f"SELECT relay_url, method, access, src, first_seen, delay_ms\n"
                         f"FROM bb.sightings_of(id = '{S.EID}')\nORDER BY first_seen, relay_url;"))
    stopped = W.block(
        "stopped", f"Stopped serving it: {n(P['stopped'])} relay",
        W.table([C("Relay", "key"), C("Presence", "state", r=True), C("Served first", "time", k="served first"),
                 C("Gone", "time"), C("Cause", "words")],
                [[W.relay(url_of(STOPPED)), W.lens("presence", "absent"),
                  stamp(t(LIVE[1][1])) + f" {d('live')}",
                  stamp(t(GONE_AT), ms=False) + f" <span class=\"words\">session</span> {session(GONE_SESSION)}",
                  "<code>unexplained</code>: no cause in the record"]], size="wide")
        + W.say("An audit asked again for the time of the event and the relay did not send it. It counts as "
                "<code>absent</code> from that moment, and as one of the relays that stopped serving it."),
        aside="a gone transition after a sighting", span=7, h=3,
        source=W.src(["bb.transition", "bb.presence_of(id, at)"], json=f"{EV_JSON}/sightings?presence=absent",
                     sql=f"SELECT relay_url, state, at, session\nFROM bb.transition\nWHERE created_at = {S.CREATED_AT} AND id = '{S.EID}'\nORDER BY at;"))
    write = W.block(
        "write", "The author’s write relays",
        W.say(f"From their kind {d(10002)} of {stamp(datetime.fromtimestamp(1790812911, UTC), ms=False)}, the version "
              f"that held at <code>created_at</code>, never the current one. Only the versions stored here count.")
        + W.table([C("Relay", "key"), C("Presence", "state", r=True), C("Proof", "words")],
                  [[W.relay(u), W.lens("presence", p_), w] for u, p_, w in WRITE], size="mid"),
        aside=f"list {d('5c1e…a0b2')}", span=5, h=3,
        source=W.src(["bb.write_relay_span", "bb.presence_of(id, at)"], json=EV_JSON,
                     sql=f"SELECT url, t_from, t_to\nFROM bb.write_relay_span\nWHERE pubkey = '{S.PUBKEY}'\n"
                         f"  AND t_from <= {S.CREATED_AT} AND {S.CREATED_AT} < t_to;"))
    return W.group("provenance", "Which relays had it",
                   "A sighting is a fact that never changes. Absence is claimed only where a closed session covered the "
                   "time of the event and did not find it, or an audit found it gone.",
                   timeline, seen, stopped, write)


def event_page():
    meta = (f'<p class="content-meta"><code>created_at</code> {d(S.CREATED_AT)}{SEP}{stamp(CREATED, ms=False)}'
            f"{SEP}{q(len(CONTENT.encode()), 'B')}{SEP}tags: <code>t</code> ×{d(2)}</p>" + tags_table(EVENT["tags"]))
    body = (title_of(f"kind {d(1)} (text note)", S.EID, EV_JSON, note=S.NOTE)
            + "\n" + event_answer()
            + "\n" + W.grid(content_block(CONTENT, meta), facts_block(event_facts(), S.EID))
            + "\n" + provenance_group()
            + "\n" + W.grid(signed_block(EVENT, "exactly as stored")))
    return W.Page("event.html", EV_PATH, f"Event {SHORT}", body, place="Events", json=EV_JSON,
                  cli=f"bigbrotr event {S.NOTE}", state="a token holder, store full, provenance all")


# ---------------------------------------------------------------- the two lists behind the counts
ABSENT = [
    ("wss://bitcoiner.social", "2026-12-04 02:11Z", f"session {d('#81,512,330')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 12:00Z')} to {W.at('2026-11-28 18:00Z')}, ended <code>ok</code>", None),
    ("wss://brb.io", "2026-12-02 21:40Z", f"session {d('#81,601,877')} <code>neg</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.einundzwanzig.space", "2026-12-03 13:00Z", f"session {d('#81,388,120')} <code>neg</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.example.org", "2026-12-01 06:14Z", f"session {d('#81,377,950')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 14:00Z')} to {W.at('2026-11-28 15:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.orangepill.dev", "2026-12-05 09:30Z", f"session {d('#81,700,412')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-30 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.rocks", "2026-12-06 17:02Z", f"session {d('#81,744,019')} <code>neg</code> anon, window "
     f"{W.at('2026-11-27 00:00Z')} to {W.at('2026-12-01 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.sethforprivacy.com", "2026-12-03 04:48Z", f"session {d('#81,640,201')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 08:00Z')} to {W.at('2026-11-28 20:00Z')}, ended <code>ok</code>", None),
    ("wss://relay.nostr.info", "2026-12-07 11:15Z", f"session {d('#81,802,566')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
    ("wss://relay.snort.social", "2026-12-02 15:10Z", f"<code>gone</code> transition, session {d('#81,630,044')}; served it "
     f"before: <code>live</code>, first seen {W.at('2026-11-28 14:03:11.902Z')}", "<code>unexplained</code>: no cause in the record"),
    ("wss://relay.wellorder.io", "2026-12-04 23:57Z", f"session {d('#81,690,048')} <code>neg</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
]
NOT_ASKED = f"No closed history session covers {d('2026-11-28 14:03:11Z')}&nbsp;yet"
REASON_WORD = {"not_asked": "not asked", "refused": "unknown: refused", "not_provable": "unknown: cannot be proved"}   # web.md:442
UNKNOWN = [
    ("wss://nostr.bongbong.com", "not_asked", NOT_ASKED),
    ("wss://nostr.cercatrova.me", "refused", "The sessions over that time ended <code>refused_auth</code>"),
    ("wss://nostr.hifish.org", "not_asked", NOT_ASKED),
    ("wss://nostr.inosta.cc", "not_provable", "The session over that time ended "
                                              "<code>inconsistent</code>"),
    ("wss://nostr.milou.lol", "not_asked", NOT_ASKED),
    ("wss://nostr.oxtr.city", "refused", "The sessions over that time ended <code>refused_age</code>"),
    ("wss://relay.example.net", "not_asked", NOT_ASKED),
    ("wss://relay.nostrplebs.com", "not_provable", "A saturated second: the relay cut its answer "
                                                "at its limit inside that second"),
    ("wss://relay.orangepill.dev", "not_asked", NOT_ASKED),
    ("wss://relay.piazza.today", "refused", "The sessions over that time ended <code>refused_size</code>"),
]


def list_page(file, which):
    count = P[which]
    back = (f'<p class="back">Event {a(EV_PATH, d(SHORT))}{SEP}kind {d(1)} (text note) by '
            f'<span class="d">{W.esc(S.NAME)}</span></p>')
    r = P["unknown_by_reason"]
    if which == "absent":
        head = f"Absent at the last check on {n(count)} relays"
        lede = (f"Of {n(P['relays'])} collected relays, at {AT_WORDS}. Each relay has its proof and its own date: a closed "
                f"history session that covered {stamp(CREATED, ms=False)} and ended without the event, or a "
                f"<code>gone</code> transition after the relay served it. {n(P['stopped'])} of them stopped serving it.")
        tbl = W.table([C("Relay", "key"), C("Absent as of", "time", k="absent as of", cls="br"), C("Proof", "words"), C("Removal cause", "words", k="cause")],
                      [[W.relay(u), W.at(asof_), proof, cause or '<span class="na">–</span>'] for u, asof_, proof, cause in ABSENT], size="wide")
        src_sql = (f"SELECT relay_url, absent_as_of, proof\nFROM bb.presence_of(id = '{S.EID}', at = now())\n"
                   "WHERE presence = 'absent'\nORDER BY relay_url;")
    else:
        head = f"Unknown on {n(count)} relays"
        lede = (f"Of {n(P['relays'])} collected relays, at {AT_WORDS}: unknown {n(count)}, that is not asked "
                f"{n(r['not_asked'])}{SEP}unknown: refused {n(r['refused'])}{SEP}cannot be proved "
                f"{n(r['not_provable'])}. BigBrotr cannot say whether these relays have the event: unknown is not absent.")
        tbl = W.table([C("Relay", "key"), C("Reason", "words", k="reason", cls="br"), C("What it means", "words", k="what it means")],
                      [[W.relay(u), W.lens("presence", "unknown", REASON_WORD[rs], True), w] for u, rs, w in UNKNOWN], size="mid")
        src_sql = (f"SELECT relay_url, reason\nFROM bb.presence_of(id = '{S.EID}', at = now())\n"
                   "WHERE presence = 'unknown'\nORDER BY relay_url;")
    # the cursor holds the key of the last row shown (api.md#pagination): the next page starts after it
    last = (ABSENT if which == "absent" else UNKNOWN)[-1][0]
    key = W.cursor([last], f"id={S.EID}&presence={which}")
    nxt = f"{EV_PATH}?presence={which}&cursor={key}"
    lensed = W.lens("presence", which, head, True)    # the head carries the lens of the presence it lists
    blk = W.block("list", lensed, W.lede(lede) + tbl
                  + W.pager(f"relays {d(1)} to {d(10)} of {n(count)}{SEP}ordered by relay address", nxt),
                  source=W.src(["bb.presence_of(id, at)"], json=f"{EV_JSON}/sightings?presence={which}", sql=src_sql))
    body = back + W.title("Event", W.ident(S.EID), json=f"{EV_JSON}/sightings?presence={which}") + "\n" + blk
    plain = f"{'Absent at the last check on' if which == 'absent' else 'Unknown on'} {count:,} relays"
    return W.Page(file, f"{EV_PATH}?presence={which}", f"{plain} · Event {SHORT}", body, place="Events",
                  json=f"{EV_JSON}/sightings?presence={which}",
                  cli=f"bigbrotr event {S.NOTE} --absence" if which == "absent" else None,
                  state=f"the {which} relays of the example event, with their {'proofs' if which == 'absent' else 'reasons'}")


# ---------------------------------------------------------------- an address: the current version, and an older one
ADDR_ID = "c7e14b0a5d93f2e861b4a07c3d9e52f18a6b0c4d7e29f3a15b8c6d0e4f7a9b21"
OLD_ID = "5a0e9c3b7d14f2a68e1b5c07d9f3a2e4b6c8d0f1a3e5c7b9d2f4a6c8e0b1d3f5"
D_TAG = "relay-overlap-2026-11"
NADDR = naddr1(30023, S.PUBKEY, D_TAG)
COORD = f"30023:{S.PUBKEY}:{D_TAG}"
# the article, whole (its signed event carries all of it); the Content block shows its first 4 KB (web.md#event)
ARTICLE = (pathlib.Path(__file__).with_name("article-30023.txt")).read_text().rstrip("\n")
ARTICLE_CUT = ARTICLE.encode()[:4096].decode(errors="ignore").rsplit(" ", 1)[0]


CURRENT_RULE = ("The current version: the highest <code>created_at</code> among the versions stored here; at equal "
                "<code>created_at</code>, the lowest id. A version whose <code>created_at</code> is more than one day after "
                "its arrival (its first sighting) does not compete, so a date in the future never wins.")
ADDR_P = {"relays": 1482, "served": 19, "announced": 0, "absent": 311, "stopped": 0, "unknown": 1152,
          "unknown_by_reason": {"not_asked": 1130, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0}}
OLD_P = {"relays": 1482, "served": 16, "announced": 1, "absent": 340, "stopped": 0, "unknown": 1125,
         "unknown_by_reason": {"not_asked": 1103, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0}}
# (host, method, first seen) of the two versions: a few rows of each, the rest behind the pager of the sightings
ADDR_SEEN = [("relay.damus.io", "live", "2026-12-01 11:11:00.390", 81520112), ("nos.lol", "live", "2026-12-01 11:11:01.002", 81520140),
             ("relay.primal.net", "live", "2026-12-01 11:11:01.517", 81520166), ("nostr.wine", "live", "2026-12-01 11:11:04.880", 81520201),
             ("relay.nostr.band", "live", "2026-12-01 11:12:10.054", 81520288), ("relay.nostr.bg", "req", "2026-12-01 14:40:12.330", 81548410)]
OLD_SEEN = [("relay.damus.io", "live", "2026-11-24 14:20:00.611", 81060012), ("nos.lol", "live", "2026-11-24 14:20:01.240", 81060057),
            ("relay.primal.net", "live", "2026-11-24 14:20:02.006", 81060081), ("nostr.mom", "req", "2026-11-24 19:02:44.910", 81088230),
            ("offchain.pub", "neg", "2026-11-25 03:15:09.420", 81110117)]


def timeline_data(created, seen, caption):
    live = [(h, "served", "live", round((t(f) - created).total_seconds(), 3), None) for h, m, f, s in seen if m == "live"]
    return {"presence": True, "origin": "created", "created_at": created, "first_seen": t(seen[0][2]), "rows": live,
            "caption": caption}


LEAN_SEEN = [("relay.damus.io", "live", "2026-11-28 14:04:10.522", 81204331), ("nos.lol", "live", "2026-11-28 14:04:11.108", 81204388),
             ("relay.primal.net", "live", "2026-11-28 14:04:11.730", 81204402), ("nostr.wine", "live", "2026-11-28 14:04:13.901", 81204519),
             ("offchain.pub", "neg", "2026-11-29 03:12:40.115", 81288102)]
DEL_SEEN = [("relay.damus.io", "live", "2026-11-26 14:00:00.704", 81130227), ("relay.primal.net", "live", "2026-11-26 14:00:01.322", 81130251),
            ("nos.lol", "live", "2026-11-26 14:00:01.870", 81130266), ("nostr.mom", "req", "2026-11-26 19:40:02.510", 81151033)]
ADDR_CREATED = datetime.fromtimestamp(1796123460, UTC)       # 2026-12-01 11:11:00
OLD_CREATED = datetime.fromtimestamp(1795530000, UTC)        # 2026-11-24 14:20:00
for _name, _eid, _created, _seen in (("address-timeline", "c7e14b0a5d93f2e861b4a07c3d9e52f18a6b0c4d7e29f3a15b8c6d0e4f7a9b21", ADDR_CREATED, ADDR_SEEN),
                                     ("replaced-timeline", "5a0e9c3b7d14f2a68e1b5c07d9f3a2e4b6c8d0f1a3e5c7b9d2f4a6c8e0b1d3f5", OLD_CREATED, OLD_SEEN),
                                     ("lean-timeline", "c49f2e07b81d4a63f5e09c2b7d18a4e6f30b9c5d2e7a14f8b6c03d9e5a2f40d5", datetime.fromtimestamp(1795874650, UTC), LEAN_SEEN),
                                     ("deleted-timeline", "e83b5d1f0a7c92e4b6d8f1a3c5e7b9d0f2a4c6e8b1d3f5a7c9e0b2d4f6a8c1e3", datetime.fromtimestamp(1795701600, UTC), DEL_SEEN)):
    CHARTS[_name] = {"form": "arrival", "src": ["bb.sightings_of(id)"], "api": _name, "asof": S.AS_OF,
                     "data": timeline_data(_created, _seen, "Only the live sightings: their time is the arrival at this host.")}
    API[_name] = (f"/v1/events/{_eid}/sightings",
                  f"SELECT relay_url, first_seen, delay_ms\nFROM bb.sightings_of(id = '{_eid}')\nWHERE method = 'live'\nORDER BY first_seen;")


def small_provenance(eid, p, seen, chart, created):
    """The provenance blocks of an event that is not the example: the timeline, the first rows of the sightings and
    the two links to the absent and unknown relays."""
    path = f"/events/{eid}"
    # one page size on every page of this kind: the first four sightings, the rest behind the pager
    rows = [(h, "announced" if m == "neg" else "served", m, t(f), s) for h, m, f, s in seen][:4]
    shown = p["served"] + p["announced"]
    timeline = W.block("timeline", "Provenance timeline", W.chart(chart),
                       aside=f"x: time after <code>created_at</code>, log scale{SEP}live sightings", h=3)
    last = rows[-1]                 # the sort key of the last row shown: first seen (ms), then the relay URL
    cur = W.cursor([int(last[3].timestamp() * 1000), url_of(last[0])], f"id={eid}")
    nxt = f"/v1/events/{eid}/sightings?cursor={cur}"
    seen_b = W.block(
        "seen", holding_now(p['served'], p['announced']),
        sightings_table(rows, later={}, created=created)
        + W.pager(f"relays {d(1)} to {d(len(rows))} of {n(shown)}{SEP}ordered by first seen", f"{path}?cursor={cur}",
                  next_text="More sightings")
        + f'<p class="more">{a(path + "?presence=absent", f"Absent at the last check: {n(p["absent"])} relays")}'
          f"{SEP}list them with their proofs</p>"
        + f'<p class="more">{a(path + "?presence=unknown", f"Unknown: {n(p["unknown"])} relays")}'
          f"{SEP}list them with the reason</p>",
        aside=f"first seen per relay and method{SEP}ordered by first seen", h=3,
        source=W.src(["bb.sightings_of(id)", "bb.presence_of(id, at)"], json=f"/v1/events/{eid}/sightings",
                     sql=f"SELECT relay_url, method, access, src, first_seen, delay_ms\n"
                         f"FROM bb.sightings_of(id = '{eid}')\nORDER BY first_seen, relay_url;"))
    return W.group("provenance", "Which relays had it",
                   "A sighting is a fact that never changes. Absence is claimed only where a closed session covered the "
                   "time of the event and did not find it, or an audit found it gone.", timeline, seen_b)


def write_line(served, declared, list_day, tail=""):
    return (f'<p class="first">On {n(served)} of the author\u2019s {n(declared)} write relays '
            f'<span class="aside-w">(their kind {d(10002)} of {W.day(list_day)}, the list of that time stored here)</span>'
            f"{tail}</p>")


def third_line(eid, delay, stopped, refs):
    c, r, rp, z = refs
    first = q("< 2", "s") if delay is None else delay
    stop = "no relay stopped serving it" if not stopped else f"{n(stopped)} relay stopped serving it"
    return (f"<p>{first} first live sighting after <code>created_at</code>{SEP}{stop}{SEP}"
            + refs_words(eid, refs) + "</p>")


def refs_words(eid, refs):
    """The counts of the events that cite this one: a count above 0 is a link to the list, a 0 is not."""
    c, r, rp, z = refs
    def ln(kinds, v, words):
        return a(f"/events?kinds={kinds}&%23e={eid}", words) if v else words
    return (f"cited by {ln('1', c, n(c) + ('&nbsp;note' if c == 1 else '&nbsp;notes'))}{SEP}reactions {ln('7', r, n(r))}"
            f"{SEP}reposts {ln('6,16', rp, n(rp))}{SEP}zaps {ln('9735', z, n(z))}")


DRAFT = ("# Relay overlap, November 2026 (draft)\n\nThis month I counted, for each note of kind 1, how many relays served "
         "it. Notes for the method: take the relays that covered the whole month; leave out a relay that refused "
         "history.\n\n## Results\n\nTo do: the share on one relay only")


def article(eid, created, ins, marks_words, p, seen, chart, json_path, top="", tail_write="", refs=(2, 18, 1, 0), after="",
            text=ARTICLE, size=f"{len(ARTICLE.encode()):,}"):
    """An addressable event, whole: the answer, the content, the facts, the provenance and the signed event."""
    meta = (f'<p class="content-meta"><code>created_at</code> {d(int(created.timestamp()))}{SEP}'
            f"{stamp(created, ms=False)}{SEP}{q(size, 'B')}" + (f", cut at&nbsp;{q(4, 'KB')}" if text is ARTICLE else "") + f"{SEP}"
            f"tags: <code>d</code>, <code>title</code>, <code>published_at</code>, <code>t</code> ×{d(3)}</p>"
            + (f'<p class="more">{a(f"/events/{eid}?content=all", "Show all")} {q(size, "B")}</p>' if text is ARTICLE else ""))
    ans = answer([write_line(3, 4, "2026-10-01", tail_write), f"<p>{presence_line(p, AT_WORDS, '/events/' + eid)}</p>",
                  third_line(eid, None, p["stopped"], refs)],
                 W.src(["bb.presence_of(id, at)", "bb.write_relay_span"], json=json_path,
                       sql=f"SELECT presence, reason, count() AS relays\nFROM bb.presence_of(id = '{eid}', at = now())\n"
                           "GROUP BY presence, reason;"))
    facts = event_facts(eid=eid, kind="30023 <span class=\"unit\">long-form content</span>", created=int(created.timestamp()),
                        ins=ins, note=None, marks_words=marks_words)
    # kind:pubkey:d: the key breaks 32/32, its colon ends the line, the d tag starts the next one
    k = S.PUBKEY
    facts.insert(2, ("address", f'<span class="id64"><span>30023:{k[:32]}</span><span>{k[32:]}:</span></span>'
                                f'<wbr>{d(D_TAG)}'))
    # the naddr in lines of 32 characters, as an id: every line breaks at the same place on every page
    facts.insert(3, ("naddr", '<span class="d id64 lines">' + "<wbr>".join(f"<span>{NADDR[i:i + 32]}</span>" for i in range(0, len(NADDR), 32))
                     + "</span>"))
    content = W.block("content", "Content", author_line()
                      + f'<div class="content" data-check-skip="fonts">{W.esc(ARTICLE_CUT + " …" if text is ARTICLE else text)}</div>' + meta,
                      aside=f"plain text{SEP}links not followed" + (f"{SEP}cut at&nbsp;{q(4, 'KB')}" if text is ARTICLE else ""),
                      span=12 if text is ARTICLE else 7,
                      source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{eid}",
                                   sql=f"SELECT content, tags FROM bb.event_by_id(id = '{eid}');"))
    ev = {"id": eid, "pubkey": S.PUBKEY, "created_at": int(created.timestamp()), "kind": 30023,
          "tags": [["d", D_TAG], ["title", text.split("\n", 1)[0].removeprefix("# ")], ["published_at", str(int(created.timestamp()))],
                   ["t", "nostr"], ["t", "relays"], ["t", "statistics"]],
          "content": text, "sig": sig_of(eid)}
    signed = W.block("signed", "Signed event",
                     f'<pre class="code signed" data-check-skip="fonts">{W.esc(event_json(ev))}</pre>'
                     + W.cap("Copy: one click selects the whole event."),
                     aside="exactly as stored", source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{eid}",
                                                               sql=f"SELECT id, pubkey, created_at, kind, tags, content, sig\n"
                                                                   f"FROM bb.event_by_id(id = '{eid}');"))
    replaced = "replaced" in marks_words.split(" · ")
    return (title_of(f"kind {d(30023)} (long-form content)", eid, json_path,
                     extra=[f"marked {d('replaced')}"] if replaced else None)
            + top + "\n" + ans + after
            # a long article is taller than the facts: the facts first, then the text over the whole width (its
            # lines keep the measure), so no column stands empty beside it
            + "\n" + (W.grid(facts_block(facts, eid, span=12), content) if text is ARTICLE else W.grid(content, facts_block(facts, eid)))
            + "\n" + small_provenance(eid, p, seen, chart, created)
            + "\n" + W.grid(signed))


def address_page():
    versions = a(f"/events?kinds=30023&authors={S.NPUB}&%23d={D_TAG}", f'<span class="nowrap">{n(4)} versions stored</span>')
    # the address after the answer about presence, as a note: the same form as the replaced version
    after = "\n" + W.notice("note", "This event is the current version of its address",
                           f'The address {d("30023:74b5…9742:")}<wbr>{d(D_TAG)} has {versions}. {CURRENT_RULE}')
    body = article(ADDR_ID, ADDR_CREATED, "2026-12-01", "not deleted · not expired · not vanished · current version",
                   ADDR_P, ADDR_SEEN, "address-timeline", f"/v1/events/{NADDR}", top=after,
                   tail_write=f"{SEP}{W.lens('presence', 'unknown', 'not asked', True)} on {n(1)}: {W.relay('wss://nostr.example.org')}")
    return W.Page("event-address.html", f"/events/{NADDR}", "Event 30023:74b5…9742", body, place="Events",
                  json=f"/v1/events/{NADDR}", cli=f"bigbrotr event {COORD}",
                  state="an address (naddr1 or kind:pubkey:d): the current version")


def replaced_page():
    note = "\n" + W.notice("note", "Replaced by a newer version",
                           f"The address {d('30023:74b5…9742:')}<wbr>{d(D_TAG)} has a newer version: "
                           f"{a(f'/events/{NADDR}', short_id(ADDR_ID))} of {W.at('2026-12-01 11:11:00Z')}. This page shows the "
                           "version that was asked for by its id, as it was stored.")
    body = article(OLD_ID, OLD_CREATED, "2026-11-24", "not deleted · not expired · not vanished · replaced",
                   OLD_P, OLD_SEEN, "replaced-timeline", f"/v1/events/{OLD_ID}", top=note,
                   tail_write=f"{SEP}{W.lens('presence', 'unknown', 'not asked', True)} on {n(1)}: {W.relay('wss://nostr.example.org')}",
                   refs=(0, 6, 0, 0), text=DRAFT, size=f"{len(DRAFT.encode()):,}")
    return W.Page("event-replaced.html", f"/events/{OLD_ID}", f"Event {short_text(OLD_ID)}", body, place="Events",
                  json=f"/v1/events/{OLD_ID}", cli=f"bigbrotr event {OLD_ID}",
                  state="an older version of an address, opened by its id (marks.replaced)")


def short_id(eid):
    return f'<span class="d" title="{eid}">{eid[:4]}…{eid[-4:]}</span>'


def short_text(eid):
    return f"{eid[:4]}…{eid[-4:]}"


# ---------------------------------------------------------------- a kind stored lean
LEAN_ID = "c49f2e07b81d4a63f5e09c2b7d18a4e6f30b9c5d2e7a14f8b6c03d9e5a2f40d5"
LEAN_PUB = "e2ccf7cf20403f3f2a4a55b328f0de3be38558a7d5f33632fdaaefc726c1c8eb"
LEAN_NPUB = npub1(LEAN_PUB)


def lean_page():
    created = 1795874650                   # 2026-11-28 14:04:10
    ev = {"id": LEAN_ID, "pubkey": LEAN_PUB, "created_at": created, "kind": 7,
          "tags": [["e", S.EID], ["p", S.PUBKEY]], "content": None, "sig": sig_of(LEAN_ID)}
    note = W.notice("note", f"Content not kept for kind {d(7)} (level {d('lean')})",
                    "The id and the signature were checked at admission, on the full event.",
                    f"Kept: <code>id</code>, <code>pubkey</code>, <code>kind</code>, <code>created_at</code>, "
                    f"<code>tags</code>, <code>sig</code>; content length {q(2, 'B')}. This event cannot be served back as a "
                    "valid Nostr event.")
    tags = tags_table(ev["tags"]) + W.say(f"A reaction to event {a(EV_PATH, d(SHORT))}, a note by <span class=\"d\">{W.esc(S.NAME)}</span>.")
    content = W.block("content", "Content",
                      author_line(name="sato", npub=LEAN_NPUB, nip05=None, pubkey=LEAN_PUB)
                      + W.say(W.unknown("content not kept for kind 7") + ' (<code>"7" = "lean"</code>).')
                      + f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}'
                        f"{stamp(datetime.fromtimestamp(created, UTC), ms=False)}{SEP}tags: <code>e</code>, <code>p</code></p>"
                      + tags,
                      aside=f"level {d('lean')}", span=7,
                      source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{LEAN_ID}",
                                   sql=f"SELECT level, content, tags FROM bb.event_by_id(id = '{LEAN_ID}');"))
    facts = event_facts(eid=LEAN_ID, kind="7 <span class=\"unit\">reaction</span>", created=created, level="lean",
                        level_words="content not kept; tags and signature kept", note=None)
    facts[2] = ("author", f'<a href="{W.href("/authors/" + LEAN_NPUB)}"><span class="d">{W.fmt.ident(LEAN_NPUB, 32)}</span></a>')
    lean_p = {"relays": 1482, "served": 9, "announced": 1, "absent": 402, "unknown": 1070,
              "unknown_by_reason": {"not_asked": 1048, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0}}
    ans = answer([f'<p class="first">{W.unknown("The author\u2019s relay list of that time is not stored here")} '
                  f'<span class="aside-w">(no kind {d(10002)} of <span class="d">sato</span> held at <code>created_at</code> among the versions '
                  "stored here)</span></p>",
                  f"<p>{presence_line(lean_p, AT_WORDS, f'/events/{LEAN_ID}')}</p>",
                  third_line(LEAN_ID, None, 0, (0, 0, 0, 0))],
                 W.src(["bb.presence_of(id, at)", "bb.write_relay_span"], json=f"/v1/events/{LEAN_ID}",
                       sql=f"SELECT presence, reason, count() AS relays\nFROM bb.presence_of(id = '{LEAN_ID}', at = now())\n"
                           "GROUP BY presence, reason;"))
    body = (title_of(f"kind {d(7)} (reaction)", LEAN_ID, f"/v1/events/{LEAN_ID}", level="lean")
            + "\n" + note + "\n" + ans
            + "\n" + W.grid(content, facts_block(facts, LEAN_ID))
            + "\n" + small_provenance(LEAN_ID, lean_p, LEAN_SEEN, "lean-timeline", datetime.fromtimestamp(created, UTC))
            + "\n" + W.grid(signed_block(ev, "as stored, not a valid Nostr event", not_kept="<code>content</code> (level "
                                         "<code>lean</code>): the document gives <code>null</code>.")))
    return W.Page("event-lean.html", f"/events/{LEAN_ID}", f"Event {short_text(LEAN_ID)}", body, place="Events",
                  json=f"/v1/events/{LEAN_ID}", cli=f"bigbrotr event {LEAN_ID}", state="a kind stored lean: content not kept")


# ---------------------------------------------------------------- provenance off for the insert period
UNREC_ID = "4f1a8c2e6b09d37f5a1e4c8b2d06f9a3e7b5c1d8f4a2e6b0c9d3f7a5e1b8c40e"


def unrecorded_page():
    created = 1773497040                   # 2026-03-14 14:04:00
    text = "Testing a new relay set before the move. If you read this, the old one still works."
    ev = {"id": UNREC_ID, "pubkey": S.PUBKEY, "created_at": created, "kind": 1, "tags": [], "content": text,
          "sig": sig_of(UNREC_ID)}
    nr = W.unknown("not recorded")
    ans = answer(
        [f'<p class="first">Which relays had it: {nr} in this installation.</p>',
         f"<p>Provenance was <code>off</code> from {W.day('2026-02-01')} to {W.day('2026-03-31')}; this event was inserted on "
         f"{W.day('2026-03-14')}, in that period. So its sightings and its presence on each relay, the author’s write "
         f"relays among them, were not recorded (<code>missing</code> in the document). Provenance has been <code>all</code> since {W.day('2026-04-01')}: sightings are "
         "recorded from then on, never for the time before.</p>",
         f"<p>First live sighting: {nr}{SEP}" + refs_words(UNREC_ID, (3, 12, 0, 0)) + "</p>"],
        W.src(["bb.event_by_id(id)"], json=f"/v1/events/{UNREC_ID}",
              sql=f"SELECT id, ins\nFROM bb.event_by_id(id = '{UNREC_ID}');"))
    facts = event_facts(eid=UNREC_ID, created=created, ins="2026-03-14", provenance="off", note=None)
    facts[-1] = ("provenance", d("off"), f"for the insert days {W.day('2026-02-01')} to {W.day('2026-03-31')}")
    meta = f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}{stamp(datetime.fromtimestamp(created, UTC), ms=False)}{SEP}no tags</p>'
    content = W.block("content", "Content", author_line() + f'<div class="content">{W.esc(text)}</div>' + meta,
                      aside=f"plain text{SEP}links not followed", span=7,
                      source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{UNREC_ID}",
                                   sql=f"SELECT content, tags FROM bb.event_by_id(id = '{UNREC_ID}');"))
    prov = W.group("provenance", "Which relays had it",
                   "A sighting is a fact that never changes; this one was not recorded.", W.block("unrec", "Sightings",
                   f'<div class="hatch unrec-box"><p class="on-hatch">Not recorded in this installation: provenance was '
                   f"<code>off</code> for the insert day {W.day('2026-03-14')}. Not “0&nbsp;relays”: BigBrotr did "
                   "not keep which relays sent it.</p></div>",
                   aside="provenance periods from <code>/v1/meta</code>", h=3,
                   source=W.src([], json="/v1/meta", words="the provenance periods of <code>/v1/meta</code>", pg=True)))
    body = (title_of(f"kind {d(1)} (text note)", UNREC_ID, f"/v1/events/{UNREC_ID}")
            + "\n" + ans + "\n" + W.grid(content, facts_block(facts, UNREC_ID)) + "\n" + prov
            + "\n" + W.grid(signed_block(ev, "exactly as stored")))
    return W.Page("event-unrecorded.html", f"/events/{UNREC_ID}", f"Event {short_text(UNREC_ID)}", body, place="Events",
                  json=f"/v1/events/{UNREC_ID}", cli=f"bigbrotr event {UNREC_ID}",
                  state="provenance off for the insert period of the event")


# ---------------------------------------------------------------- deleted, public mode, anonymous
DEL_ID = "e83b5d1f0a7c92e4b6d8f1a3c5e7b9d0f2a4c6e8b1d3f5a7c9e0b2d4f6a8c1e3"
KIND5 = "7a3e2b9d4c1f08e6a5b3d7c9e1f04a2b6d8c0e3f5a7b9d1c4e6f8a0b2d5c9017"


def deleted_public_page():
    created = 1795701600                   # 2026-11-26 14:00:00
    mark = W.notice("note", "Deleted by its author",
                    f"A kind {d(5)} event of the same author, {a('/events/' + KIND5, short_id(KIND5))} of "
                    f"{W.at('2026-12-04 10:12:40Z')}, targets it with an <code>e</code> tag (NIP-09). In public mode this page "
                    "shows its metadata and the mark, not its content, tags or signature.")
    p_ = {"relays": 1482, "served": 11, "announced": 0, "absent": 380, "unknown": 1091,
          "unknown_by_reason": {"not_asked": 1060, "refused": 21, "not_provable": 10, "restricted_kind": 0, "removed": 0}}
    ans = answer([write_line(3, 4, "2026-10-01", f"{SEP}{W.lens('presence', 'absent', 'absent', True)} as of "
                                                 f"{W.day('2026-12-05')} on {n(1)}: {W.relay('wss://nostr.example.org')}"),
                  f"<p>{presence_line(p_, AT_WORDS, '/events/' + DEL_ID)}</p>",
                  third_line(DEL_ID, None, 0, (1, 4, 0, 0))],
                 W.src(["bb.presence_of(id, at)", "bb.write_relay_span"], json=f"/v1/events/{DEL_ID}",
                       sql=f"SELECT presence, reason, count() AS relays\nFROM bb.presence_of(id = '{DEL_ID}', at = now())\n"
                           "GROUP BY presence, reason;"))
    facts = event_facts(eid=DEL_ID, created=created, ins="2026-11-26", note=None,
                        marks_words="deleted · not expired · not vanished · current version")
    facts = [r for r in facts if r[0] not in ("signature",)]
    facts.append(("content, tags, signature", "not shown: deleted by the author", None, True))
    # the Content block keeps its place, so the page has the layout of every event page
    withheld = W.block("content", "Content",
                       W.say("<b>Not shown</b>: deleted by the author. In public mode the content, the tags and the signature of a deleted event are not "
                             "served; its id, its marks and its sightings stay."), span=7,
                       source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{DEL_ID}",
                                    sql=f"SELECT deleted FROM bb.event_by_id(id = '{DEL_ID}');"))
    body = (title_of(f"kind {d(1)} (text note)", DEL_ID, f"/v1/events/{DEL_ID}", checks=False,
                     extra=[f"marked {d('deleted')}"])
            + "\n" + mark + "\n" + ans + "\n" + W.grid(withheld, facts_block(facts, DEL_ID, span=5))
            + "\n" + small_provenance(DEL_ID, p_, DEL_SEEN, "deleted-timeline", datetime.fromtimestamp(created, UTC)))
    return W.Page("event-deleted-public.html", f"/events/{DEL_ID}", f"Event {short_text(DEL_ID)}", body, place="Events",
                  json=f"/v1/events/{DEL_ID}", operator=False, public=True,
                  state="an anonymous visitor, public mode: a deleted event shows its metadata and the mark")


# ---------------------------------------------------------------- not found yet, and not found
MISS_ID = "3b7f0e2a9c5d18f4b6a2e0c7d9f1b3a5c8e0f2d4a6b8c1e3f5a7d9b0c2e4f61a"


def index_incomplete_page():
    body = (W.title("Event", W.ident(MISS_ID), json=f"/v1/events/{MISS_ID}")
            + "\n" + break_ways(W.notice("warn", f"Not found yet: the index is incomplete for insert day {W.day('2026-12-08')} ({q(73, '%')})",
                              "The event may be stored. The id index of that day is being rebuilt, and an id is found only "
                              "when its day is complete. “Not found” would be wrong now.",
                              f"Try again in {q(30, 's')} (the answer carries <code>Retry-After: 30</code>), or follow the "
                              f"rebuild on the {a('/status', 'status page')}: its derived line reads “1 insert day marked: "
                              f"{d('2026-12-08')}, {q(73, '%')}”.",
                              ways=[f"bigbrotr event {MISS_ID}", "bigbrotr status"]), MISS_ID)
            + "\n" + W.cap(f"HTTP {d(503)} <code>index-incomplete</code>{SEP}{a('/status', 'status page')}"))
    return W.Page("event-index-incomplete.html", f"/events/{MISS_ID}", "Not found yet", body, place="Events",
                  json=f"/v1/events/{MISS_ID}", status=503, as_of=W.at("2026-12-09 10:44:05Z"),
                  state="503 index-incomplete: the id index of an insert day is being rebuilt")


def not_found_page():
    body = (W.title("Event", W.ident(MISS_ID), json=f"/v1/events/{MISS_ID}")
            + "\n" + break_ways(W.notice("note", nothing("No event with this id in the record"),
                              "No event with this id is stored in this installation, and the id index is complete. This does "
                              "not say that the event does not exist: this installation has only what the relays it "
                              "collects sent it.",
                              "Paste another id, or look at the relays that this installation collects.",
                              ways=[f"bigbrotr event {MISS_ID}", "bigbrotr relay list"]), MISS_ID)
            + "\n" + W.ubox(MISS_ID)
            + "\n" + W.cap(f"HTTP {d(404)} <code>not-found</code>{SEP}{a('/relays', 'Relays collected here')}"))
    return W.Page("event-not-found.html", f"/events/{MISS_ID}", "Not found", body, place="Events",
                  json=f"/v1/events/{MISS_ID}", status=404, state="404 not-found: the index is complete")


# ---------------------------------------------------------------- imported data only
IMP_ID = hashlib.sha256(b"imported event").hexdigest()
IMP_SRC = "export:staging"
IMP_SEEN = [("relay.damus.io", "live", "2026-02-11 09:30:01.214"), ("nos.lol", "live", "2026-02-11 09:30:01.880"),
            ("relay.primal.net", "live", "2026-02-11 09:30:02.402"), ("nostr.wine", "req", "2026-02-11 13:02:40.118")]


def imported_page():
    created = 1770802200                   # 2026-02-11 09:30:00
    note = W.notice("note", "Imported data only: this installation collects nothing",
                    f"<code>collection.roles</code> is empty and <code>imports</code> is set in <code>/v1/meta</code>. This event "
                    f"was imported from <code>{IMP_SRC}</code> on {W.day('2026-03-14')}. Its sightings are those of the "
                    "installation that made the export; no relay was asked from here, so absence, coverage and health are "
                    "not collected or not measured by this installation.",
                    )
    ans = answer([f'<p class="first">The author’s write relays: {W.unknown("not collected")} '
                  '<span class="aside-w">(no relay is asked from here, so no presence is claimed beyond the import)</span></p>',
                  f"<p>Imported from <code>{IMP_SRC}</code>: {W.lens('presence', 'served', 'served by', True)} {n(4)}{SEP}"
                  f"the other relays: {W.unknown('not collected')}.</p>",
                  f"<p>No live sighting here: a time from another installation is not an arrival here{SEP}"
                  + refs_words(IMP_ID, (2, 5, 0, 0)) + "</p>"],
                 W.src(["bb.sightings_of(id)"], json=f"/v1/events/{IMP_ID}",
                       sql=f"SELECT relay_url, method, src, first_seen\nFROM bb.sightings_of(id = '{IMP_ID}')\nORDER BY first_seen;"))
    facts = event_facts(eid=IMP_ID, created=created, ins="2026-03-14", note=None)
    facts = [r for r in facts if r[0] != "provenance"]
    facts.append(("source", f"imported from <code>{IMP_SRC}</code> on {W.day('2026-03-14')}", "<code>src</code> 1: never a local sighting", True))
    # a served answer from an import says "imported" and names the import (data.md)
    rows = [[W.relay(url_of(h)), W.lens("presence", "served") + f'{SEP}<span class="words">imported</span>', d(m), stamp(t(f)),
             f"<code>{IMP_SRC}</code>"] for h, m, f in IMP_SEEN]
    seen = W.block("seen", f"Seen in the import on {n(len(IMP_SEEN))} relays",
                   W.table([C("Relay", "key"), C("Presence", "state", r=True), C("Method", "val"), C("First seen", "time"),
                            C("Source", "val", k="src")], rows, size="mid")
                   + W.cap("The times are those of the exporting installation, as it recorded them."),
                   aside=f"from <code>{IMP_SRC}</code>", h=3,
                   source=W.src(["bb.sightings_of(id)"], json=f"/v1/events/{IMP_ID}/sightings",
                                sql=f"SELECT relay_url, method, src, first_seen\nFROM bb.sightings_of(id = '{IMP_ID}')\nORDER BY first_seen;"))
    text = "Notes from the relay operators call: retention windows differ more than we thought."
    ev = {"id": IMP_ID, "pubkey": S.PUBKEY, "created_at": created, "kind": 1, "tags": [], "content": text,
          "sig": sig_of(IMP_ID)}
    content = content_block(text,
                            f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}'
                            f"{stamp(datetime.fromtimestamp(created, UTC), ms=False)}{SEP}tags: none</p>", eid=IMP_ID)
    body = (title_of(f"kind {d(1)} (text note)", IMP_ID, f"/v1/events/{IMP_ID}")
            + "\n" + note + "\n" + ans
            + "\n" + W.grid(content, facts_block(facts, IMP_ID))
            + "\n" + W.group("provenance", "Which relays had it", "Only what the import says.", seen)
            + "\n" + W.grid(signed_block(ev, "exactly as stored")))
    return W.Page("event-imported.html", f"/events/{IMP_ID}", f"Event {short_text(IMP_ID)}", body, place="Events",
                  json=f"/v1/events/{IMP_ID}", cli=f"bigbrotr event {IMP_ID}",
                  disabled={"Coverage": "not collected: this installation only imports"},
                  state="imported data only")


def pages():
    return [event_page(), list_page("event-absent.html", "absent"), list_page("event-unknown.html", "unknown"),
            address_page(), replaced_page(), lean_page(), unrecorded_page(), deleted_public_page(),
            index_incomplete_page(), not_found_page(), imported_page()]
