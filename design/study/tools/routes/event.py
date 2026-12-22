"""Event page (`/events/{id}`): one event, whether it is where its author says they write, which relays had it, when
each one first had it, with which proof, and whether a relay did not return it when asked again (web.md#event).

The page answers first, in three lines: the author's write relays, the presence on the collected relays with its
meter of four parts, and the first live sighting with what cites the event. Then the content, the stored fields,
the provenance and the signed event.

Files: event.html (an anonymous reader in public mode), event-absent.html and event-unknown.html (the two lists
behind the presence counts), event-address.html (a coordinate, naddr1 or kind:pubkey:d: the current version),
event-replaced.html (an older version opened by its id), event-lean.html (a kind stored lean),
event-unrecorded.html (provenance off for the insert period), event-deletion-requested.html (a token holder: an
event that a deletion request marks), event-deleted-public.html (the same event for an anonymous reader: metadata
and the mark), event-encrypted.html (a token holder: an encrypted and restricted kind), event-withheld.html (the same
event for an anonymous reader: a withheld kind is listed for the operator only), event-index-incomplete.html (503
index-incomplete), event-not-found.html (404 not-found), event-imported.html (imported data only).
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
        ("relay.snort.social", "2026-11-28 14:03:11.902", 81204352),   # not returned to a later audit: absent now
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
STOPPED = "relay.snort.social"                 # the one relay of presence.gone: it served the event, then an audit did not get it
GONE_AT = "2026-12-02 15:10:00.000"
GONE_SESSION = 81630044
GONE = P["stopped"]                            # presence.gone of the event document
assert len(LIVE) - 1 + len(REQ) == P["served"] and len(NEG) == P["announced"]
assert len(LIVE) + len(REQ) + len(NEG) == 27          # sightings.rows of the event document


def session(sid):
    """A session is its number as stored: 81204331 (web.md#words: "session 81388120")."""
    return d(str(sid))


def url_of(host):
    return host if "://" in host else "wss://" + host


def rows_of_sightings():
    """The 26 served and announced relays by first seen. The relay that did not return the event to a later audit is
    absent now: it is in the block "Not returned when asked again", with its first sighting, the time of the audit, the
    stored change and the removal cause (web.md#event)."""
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
               "live and did not return it to a later audit: it is under “Not returned when asked again”, not in the "
               "table.",
}
CHARTS = {
    "event-timeline": {"form": "arrival", "src": ["bb.sightings_of(id)"], "api": "event-timeline", "asof": S.AS_OF,
                       "data": TIMELINE},
}
API = {
    "event-timeline": (f"/v1/events/{S.EID}/relays",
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


def nevent1(eid):
    """NIP-19 TLV: 0 the id. No relay hint: a hint is never used, and none is printed (web.md#pages)."""
    return bech32("nevent", bytes([0, 32]) + bytes.fromhex(eid))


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
    """The author of an event: the generated avatar, the name, the npub, the NIP-05 name as written. The name and the
    NIP-05 name are content of a stranger: no language is claimed for them."""
    npub_s = f"{npub[:17]}…{npub[-7:]}"
    parts = [f'<b class="d" lang="">{W.esc(name)}</b>' if name else '<span class="muted">no profile stored</span>',
             f'<a href="{W.href("/authors/" + npub)}"><span class="d" title="{npub}">{npub_s}</span></a>']
    if nip05:
        parts.append(f'<span class="d" lang="">{W.esc(nip05)}</span> <span class="muted">(as written, not checked)</span>')
    return f'<p class="author-line">{avatar(pubkey)}<span>{SEP.join(parts)}</span></p>'


def gone_of(p):
    """presence.gone of a presence summary: the relays that served the event and did not return it to a later audit."""
    return p.get("gone", p.get("stopped", 0))


def presence_line(p, at_words, path=EV_PATH):
    """The presence line in words, with its denominator and its instant (web.md#event, api.md#presence). A reason
    with 0 relays is not printed; the parts add up to the denominator."""
    r = p["unknown_by_reason"]
    words = [W.lens("presence", "served", "served by", True) + "&nbsp;" + n(p["served"]),
             W.lens("presence", "announced", "announced by", True) + "&nbsp;" + n(p["announced"])]
    absent = W.lens("presence", "absent", "absent at the last check on", True) + "&nbsp;" + n(p["absent"])
    words.append(a(path + "?presence=absent", absent) if p["absent"] else absent)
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


RESTRICTED_LINE = "Relays serve this kind only to the keys it names, so its absence cannot be shown."


def presence_part(p, path=EV_PATH, restricted=False):
    """The second line of the answer: the presence in words, then its meter of four parts (served, announced, absent,
    unknown), so that the share that is unknown is seen at once. While relays wait in the history queue one line
    says how many. A restricted kind says why its absence is never claimed."""
    out = f"<p>{presence_line(p, AT_WORDS, path)}</p>" + W.presence_meter(p["served"], p["announced"], p["absent"], p["unknown"])
    asked = p["unknown_by_reason"]["not_asked"]
    if asked:
        out += W.cap(f"{n(asked)} relays not asked yet; the history pass asks them.")
    if restricted:
        out += W.cap(RESTRICTED_LINE)
    return out


def kind_link(kind, name):
    """A kind is a link wherever a page names it: "kind 1 (text note)" opens its kind page (web.md#pages)."""
    return a(f"/kinds/{kind}", f"kind {d(kind)}") + f" ({name})"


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


def facts_block(rows, eid, span=5):
    src = W.src(["bb.event_by_id(id)"], json=f"/v1/events/{eid}",
                sql=f"SELECT id, pubkey, kind, created_at, level, insert_day,\n"
                    f"       deletion_requested, vanish_requested, expired, replaced\n"
                    f"FROM bb.event_by_id(id = '{eid}');")
    return W.block("facts", "Event", W.facts(rows), aside="as stored", source=src, span=span)


def tags_table(tags):
    rows = []
    for i, tg in enumerate(tags):
        # a 64-hex value (an id, a key) breaks 32/32 as every full id does
        vals = "".join(f"<span>{W.ident(v) if len(v) == 64 and all(c in '0123456789abcdef' for c in v) else (W.esc(v) if v else '\"\"<span class=\"unit\">&nbsp;empty</span>')}</span>"
                       for v in tg[1:])
        rows.append(f'<tr><td class="idx">{i}</td><td>{W.esc(tg[0])}</td><td class="wrap vals">{vals}</td></tr>')
    return ('<table class="tbl dense tags" lang=""><thead><tr><th class="idx">#</th><th class="tn">Name</th><th>Values</th></tr>'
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


def stranger(html, fonts=True):
    """Content of a stranger: mono, escaped, with its line breaks. It may be in any language, so the page claims none
    for it (lang=""); a script that the two faces do not hold falls to a font of the reader's system."""
    return f'<div class="content" lang=""{" data-check-skip=\"fonts\"" if fonts else ""}>{html}</div>'


def event_json(ev):
    """The event as JSON text, two spaces of indent; a tag stays on one line, as Nostr tools print it."""
    body = json.dumps(ev, indent=2, ensure_ascii=False)
    return body.replace('[\n      "', '["').replace('",\n      "', '", "').replace('"\n    ]', '"]')


def signed_block(ev, words, not_kept=None):
    """The event exactly as stored, as escaped JSON text. One click selects it whole: the copy needs no script."""
    body = event_json(ev)
    nk = f'<p class="say">Not kept: {not_kept}</p>' if not_kept else ""
    return W.block("signed", "Signed event", nk + f'<pre class="code signed" lang="" data-check-skip="fonts">{W.esc(body)}</pre>'
                   + W.cap("Copy: one click selects the whole event."),
                   aside=words, source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{ev['id']}",
                                             sql=f"SELECT id, pubkey, created_at, kind, tags, content, sig\n"
                                                 f"FROM bb.event_by_id(id = '{ev['id']}');"))


# ---------------------------------------------------------------- the example event, whole
CONTENT = ("Ran the relay overlap numbers again on last month. Most notes are on five relays or fewer, and the three "
           "largest relays hold about half of them.\n\nMethod and SQL: https://example.org/notes/relay-overlap-2026-11")
EVENT = {"id": S.EID, "pubkey": S.PUBKEY, "created_at": S.CREATED_AT, "kind": 1,
         "tags": [["t", "nostr"], ["t", "relays"]], "content": CONTENT, "sig": S.SIG}
# the author's kind 10002 version that held at the event's created_at: its id, and each relay it lists for writes
LIST_ID = hashlib.sha256(b"relay list of 2026-10-01").hexdigest()
WRITE = [("wss://relay.damus.io", "served", f"first seen {W.at('2026-11-28 14:03:11.412Z')}, <code>live</code>"),
         ("wss://nos.lol", "served", f"first seen {W.at('2026-11-28 14:03:12.030Z')}, <code>live</code>"),
         ("wss://relay.primal.net", "served", f"first seen {W.at('2026-11-28 14:03:12.322Z')}, <code>live</code>"),
         ("wss://nostr.example.org", "absent", f"absent as of {W.at('2026-12-01 06:14Z')}: <code>req</code> session "
          f"{d('81377950')} covered {d('14:03:11Z')} and ended <code>ok</code>")]
AT_WORDS = stamp(S.AS_OF, ms=False)
AT_PARAM = f"{S.AS_OF:%Y-%m-%dT%H:%M:%SZ}"           # the instant of the page, as the parameter `at` takes it


def at_line(eid):
    """The footer line with the URL of the page at this instant: presence is "at the instant at" (web.md#pages)."""
    url = f"/events/{eid}?at={AT_PARAM}"
    return f'this page at this instant: <a href="{W.esc(url)}"><code>{W.wbr(url)}</code></a>'


def age_words(created, now=S.AS_OF):
    """The age of an instant against the data time, never against the reader's clock: "11 d before the data time"."""
    sec = (now - created).total_seconds()
    if sec >= 2 * 86400:
        return f"{q(round(sec / 86400), 'd')} before the data time"
    if sec >= 2 * 3600:
        return f"{q(round(sec / 3600), 'h')} before the data time"
    return f"{q(max(1, round(sec / 60)), 'min')} before the data time"


def answer(lines, source):
    return '<section class="answer" aria-label="The answer in short">' + "".join(lines) + source + "</section>"


def answer_src(eid, json_path=None):
    return W.src(["bb.presence_of(id, at)", "bb.write_relay_span"], json=json_path or f"/v1/events/{eid}",
                 sql=f"SELECT presence, reason, count() AS relays\nFROM bb.presence_of(id = '{eid}', at = now())\n"
                     "GROUP BY presence, reason;")


def write_line(served, declared, list_day, tail=""):
    return (f'<p class="first">On {n(served)} of the author’s {n(declared)} write relays '
            f'<span class="aside-w">(their kind {d(10002)} of {W.day(list_day)}, the list of that time stored here)</span>'
            f"{tail}</p>")


def gone_words(gone, cause="no cause in the record"):
    """"1 relay did not return it when asked again (no cause in the record)": presence.gone, with its causes from
    presence.gone_by_cause. Only `unexplained` has no cause in the record. A counted zero is 0."""
    words = f"{n(gone)}&nbsp;{'relay' if gone == 1 else 'relays'}"
    return ((a("#gone", words) if gone else words) + " did not return it when asked again"
            + (f" ({cause})" if gone and cause else ""))


def refs_words(eid, refs):
    """The counts of the events that cite this one: a count above 0 is a link to its rows, a 0 is not."""
    c, r, rp, z = refs
    def ln(kinds, v, words):
        return a(f"/events?kinds={kinds}&%23e={eid}", words) if v else words
    return (f"cited by {ln('1', c, n(c) + ('&nbsp;note' if c == 1 else '&nbsp;notes'))}{SEP}reactions {ln('7', r, n(r))}"
            f"{SEP}reposts {ln('6,16', rp, n(rp))}{SEP}zaps {ln('9735', z, n(z))}")


def third_line(eid, delay, gone, refs, cause="no cause in the record", asked=None):
    """The third line of the answer: each number from one field. asked: words in place of the gone count, for a kind
    that no audit asks again."""
    first = q("< 2", "s") if delay is None else delay
    return (f"<p>{first} first live sighting after <code>created_at</code>{SEP}{asked or gone_words(gone, cause)}{SEP}"
            + refs_words(eid, refs) + "</p>")


def event_answer():
    first = write_line(3, 4, "2026-10-01", f'{SEP}{W.lens("presence", "absent", "absent", True)} as of '
                                           f'{W.day("2026-12-01")} on {n(1)}: {W.relay("wss://nostr.example.org")}')
    return answer([first, presence_part(P), third_line(S.EID, None, GONE, (14, 31, 3, 2))], answer_src(S.EID, EV_JSON))


LEVEL_WORDS = {"full": "every field is kept", "lean": "kept without content",
               "meta": "kept without content, tags and signature"}


def event_facts(eid=S.EID, kind=1, created=S.CREATED_AT, level="full", level_words=None, marks_words="none",
                ins="2026-11-28", provenance="all", note=S.NOTE, age=True, npub=S.NPUB):
    """The stored fields of an event. The id stands in three forms that a client takes: hex, note1 and nevent1 (with no
    relay hint). The age of the event against the data time stands once, beside its created_at."""
    cdt = datetime.fromtimestamp(created, UTC)
    note = note or note1(eid)
    nev = nevent1(eid)
    in_event = f"{d(created)} in the event" + (f"{SEP}{age_words(cdt)}" if age else "")
    rows = [("id", W.ident(eid)), ("note", f'<span class="d">{W.fmt.ident(note, 32)}</span>'),
            # 68 characters: two lines of 34, so no line holds four characters alone
            ("nevent", '<span class="d id64 lines">' + "<wbr>".join(f"<span>{nev[i:i + 34]}</span>" for i in range(0, len(nev), 34))
             + "</span>", "no relay hint"),
            ("author", f'<a href="{W.href("/authors/" + npub)}"><span class="d">{W.fmt.ident(npub, 32)}</span></a>'),
            ("kind", a(f"/kinds/{kind}", d(kind)) + f' <span class="unit">{S.KIND_NAME[kind]}</span>'),
            ("<code>created_at</code>", stamp(cdt, ms=False), in_event),
            ("level", d(level), level_words or LEVEL_WORDS[level]),
            ("id check", W.lens("check_status", "ok", "recomputed, matches", True) if level == "full"
             else W.lens("check_status", "ok", "verified at admission", True),
             None if level == "full" else "on the full event; the stored row no longer gives the id"),
            ("signature", W.lens("check_status", "ok", "verified", True), "at admission, on the full event"),
            ("marks", marks_words.replace(" · ", SEP), None, True),
            ("insert day", W.day(ins)), ("provenance", d(provenance), "sightings recorded for this insert day")]
    return rows


def content_block(text, meta, span=7, aside=None, eid=None):
    body = author_line() + stranger(content_html(text)) + meta
    return W.block("content", "Content", body, aside=aside or f"plain text{SEP}links not followed", span=span,
                   source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{eid}" if eid else EV_JSON,
                                sql=f"SELECT content, tags FROM bb.event_by_id(id = '{eid or S.EID}');"))


def _nw(s):
    return f'<span class="nowrap">{s}</span>'      # a word and its time stay on one line; the list breaks after a comma


# the later transitions of a relay that is in the table: the stored values of transitions[].change, as stored
LATER = {"nostr.wine": f"{_nw(d('gone') + ' ' + W.at('2026-12-03 09:00Z'))}, {_nw(d('back') + ' ' + W.at('2026-12-04 11:20Z'))}"}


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


def seen_on(served, announced):
    """"Seen on" is only a heading; it always splits into served and announced (web.md#event). A relay that did not
    return the event to a later audit is in its own block."""
    return f"Seen on {n(served + announced)} relays: served {n(served)}{SEP}announced {n(announced)}"


SIGHTING_INTRO = ("A sighting is a fact that never changes. Absence is claimed only where a closed session covered the "
                  "time of the event and did not find it, or an audit asked again and did not get it.")


def more_lists(path, p):
    """The two links behind the counts: the absent relays with their proofs, the unknown relays with their reasons."""
    out = ""
    if p["absent"]:
        out += (f'<p class="more">{a(path + "?presence=absent", f"Absent at the last check: {n(p["absent"])} relays")}'
                f"{SEP}list them with their proofs</p>")
    if p["unknown"]:
        out += (f'<p class="more">{a(path + "?presence=unknown", f"Unknown: {n(p["unknown"])} relays")}'
                f"{SEP}list them with the reason</p>")
    return out


def sightings_src(eid):
    return W.src(["bb.sightings_of(id)", "bb.presence_of(id, at)"], json=f"/v1/events/{eid}/relays",
                 sql=f"SELECT relay_url, method, access, import_id, first_seen, delay_ms\n"
                     f"FROM bb.sightings_of(id = '{eid}')\nORDER BY first_seen, relay_url;")


def gone_block(eid, created_at, rows, count, span=7, pager=""):
    """"Not returned when asked again": a relay that served the event, and an audit that asked it again over the time
    of the event and did not get it. rows: (host, first seen, method, audit time, session, change, cause html). The
    heading says what was observed: whether the relay serves the event to another reader is not known."""
    cols = [C("Relay", "key"), C("Served first", "time", k="served first"), C("Not returned", "time", k="not returned"),
            C("Audit session", "num", k="audit session"), C("Change", "val", k="change"), C("Cause", "words", k="cause")]
    body = [[W.relay(url_of(h)), stamp(t(first)), W.at(at_[:16] + "Z"), session(sess), d(change), cause]
            for h, first, method, at_, sess, change, cause in rows]
    return W.block(
        "gone", f"Not returned when asked again: {n(count)} {'relay' if count == 1 else 'relays'}",
        W.table(cols, body, size="wide") + pager
        + W.say("An audit asked again over the time of the event, and the event was not in the answer. The relay counts "
                "as <code>absent</code> from that moment. Whether it serves the event to another reader is not known, and a "
                "<code>back</code> row can follow."),
        aside="an audit after a sighting", span=span, h=3,
        source=W.src(["bb.transition", "bb.presence_of(id, at)"], json=f"/v1/events/{eid}/relays?presence=absent",
                     sql=f"SELECT relay_url, change, at, session\nFROM bb.transition\nWHERE created_at = {created_at} AND id = '{eid}'\nORDER BY at;"))


NO_CAUSE = "<code>unexplained</code>: no cause in the record"


def provenance_group():
    rows = rows_of_sightings()
    timeline = W.block("timeline", "Provenance timeline", W.chart("event-timeline"),
                       aside=f"x: time after <code>created_at</code>, log scale{SEP}live sightings", h=3)
    seen = W.block(
        "seen", seen_on(P['served'], P['announced']),
        sightings_table(rows) + more_lists(EV_PATH, P),
        aside=f"first seen per relay and method{SEP}ordered by first seen", h=3, source=sightings_src(S.EID))
    gone = gone_block(S.EID, S.CREATED_AT, [(STOPPED, LIVE[1][1], "live", GONE_AT, GONE_SESSION, "gone", NO_CAUSE)], GONE)
    write = W.block(
        "write", "The author’s write relays",
        W.say(f"From their kind {d(10002)} of {stamp(datetime.fromtimestamp(1790812911, UTC), ms=False)}, the version "
              f"that held at <code>created_at</code>, never the current one. Only the versions stored here count.")
        + W.table([C("Relay", "key"), C("Presence", "state", r=True), C("Proof", "words")],
                  [[W.relay(u), W.lens("presence", p_), w] for u, p_, w in WRITE], size="mid"),
        aside=f"list {a('/events/' + LIST_ID, short_id(LIST_ID))}", span=5, h=3,
        source=W.src(["bb.write_relay_span", "bb.presence_of(id, at)"], json=EV_JSON,
                     sql=f"SELECT url, t_from, t_to\nFROM bb.write_relay_span\nWHERE pubkey = '{S.PUBKEY}'\n"
                         f"  AND t_from <= {S.CREATED_AT} AND {S.CREATED_AT} < t_to;"))
    return W.group("provenance", "Which relays had it", SIGHTING_INTRO, timeline, seen, gone, write)


def event_page():
    meta = (f'<p class="content-meta"><code>created_at</code> {d(S.CREATED_AT)}{SEP}{stamp(CREATED, ms=False)}'
            f"{SEP}{q(len(CONTENT.encode()), 'B')}{SEP}tags: <code>t</code> ×{d(2)}</p>" + tags_table(EVENT["tags"]))
    body = (title_of(kind_link(1, "text note"), S.EID, EV_JSON, note=S.NOTE)
            + "\n" + event_answer()
            + "\n" + W.grid(content_block(CONTENT, meta), facts_block(event_facts(), S.EID))
            + "\n" + provenance_group()
            + "\n" + W.grid(signed_block(EVENT, "exactly as stored")))
    return W.Page("event.html", EV_PATH, f"Event {SHORT}", body, place="Events", json=EV_JSON,
                  cli=f"bigbrotr event {S.NOTE}", operator=False, public=True, footer_lines=[at_line(S.EID)],
                  share_title=f"Event {SHORT} · kind 1",
                  description=seen_description(P),
                  state="an anonymous reader, public mode: a note, store full, provenance all")


# ---------------------------------------------------------------- the two lists behind the counts
ABSENT = [
    ("wss://bitcoiner.social", "2026-12-04 02:11Z", f"session {d('81512330')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 12:00Z')} to {W.at('2026-11-28 18:00Z')}, ended <code>ok</code>", None),
    ("wss://brb.io", "2026-12-02 21:40Z", f"session {d('81601877')} <code>neg</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.einundzwanzig.space", "2026-12-03 13:00Z", f"session {d('81388120')} <code>neg</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.example.org", "2026-12-01 06:14Z", f"session {d('81377950')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 14:00Z')} to {W.at('2026-11-28 15:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.orangepill.dev", "2026-12-05 09:30Z", f"session {d('81700412')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-30 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.rocks", "2026-12-06 17:02Z", f"session {d('81744019')} <code>neg</code> anon, window "
     f"{W.at('2026-11-27 00:00Z')} to {W.at('2026-12-01 00:00Z')}, ended <code>ok</code>", None),
    ("wss://nostr.sethforprivacy.com", "2026-12-03 04:48Z", f"session {d('81640201')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 08:00Z')} to {W.at('2026-11-28 20:00Z')}, ended <code>ok</code>", None),
    ("wss://relay.nostr.info", "2026-12-07 11:15Z", f"session {d('81802566')} <code>req</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
    ("wss://relay.snort.social", "2026-12-02 15:10Z", f"<code>gone</code> transition, session {d('81630044')}; served it "
     f"before: <code>live</code>, first seen {W.at('2026-11-28 14:03:11.902Z')}", NO_CAUSE),
    ("wss://relay.wellorder.io", "2026-12-04 23:57Z", f"session {d('81690048')} <code>neg</code> anon, window "
     f"{W.at('2026-11-28 00:00Z')} to {W.at('2026-11-29 00:00Z')}, ended <code>ok</code>", None),
]
NOT_ASKED = f"No closed history session covers {d('2026-11-28 14:03:11Z')}&nbsp;yet"
REASON_WORD = {"not_asked": "not asked", "refused": "unknown: refused", "not_provable": "unknown: cannot be proved"}   # web.md#event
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
    """A sub-view of the event: the absent relays with their proofs, or the unknown relays with their reasons. The
    breadcrumb says where it is: "Event 9d2d…f06b › absent relays"."""
    count = P[which]
    path = f"{EV_PATH}?presence={which}"
    back = W.crumb([(f"Event {d(SHORT)}", EV_PATH), (f"{which} relays", path)])
    r = P["unknown_by_reason"]
    if which == "absent":
        head = f"Absent at the last check on {n(count)} relays"
        lede = (f"Of {n(P['relays'])} collected relays, at {AT_WORDS}. Each relay has its proof and its own date: a closed "
                f"history session that covered {stamp(CREATED, ms=False)} and ended without the event, or a "
                f"<code>gone</code> transition after the relay served it. {n(GONE)} of them served it and did not return it "
                "when asked again.")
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
    nxt = f"{path}&cursor={key}"
    sizes = [(50, path, False), (100, f"{path}&limit=100", False), (500, f"{path}&limit=500", False)]
    lensed = W.lens("presence", which, head, True)    # the head carries the lens of the presence it lists
    blk = W.block("list", lensed, W.lede(lede) + tbl
                  + W.pager(f"relays {d(1)} to {d(10)} of {n(count)}{SEP}ordered by relay URL", nxt, sizes=sizes),
                  source=W.src(["bb.presence_of(id, at)"], json=f"{EV_JSON}/relays?presence={which}", sql=src_sql))
    body = back + W.title("Event", W.ident(S.EID), json=f"{EV_JSON}/relays?presence={which}",
                          sub=[kind_link(1, "text note"), f'by <span class="d" lang="">{W.esc(S.NAME)}</span>']) + "\n" + blk
    plain = f"{'Absent at the last check on' if which == 'absent' else 'Unknown on'} {count:,} relays"
    words = "each with its proof" if which == "absent" else "each with its reason"
    return W.Page(file, path, f"{plain} · Event {SHORT}", body, place="Events",
                  json=f"{EV_JSON}/relays?presence={which}", operator=False, public=True,
                  share_title=f"Event {SHORT} · {which} relays",
                  description=f"{plain} of {P['relays']:,}, {words}. As of {S.AS_OF:%Y-%m-%d}.",
                  cli=f"bigbrotr event {S.NOTE} --absence" if which == "absent" else f"bigbrotr event {S.NOTE} --presence unknown",
                  state=f"the {which} relays of the example event, with their {'proofs' if which == 'absent' else 'reasons'}")


# ---------------------------------------------------------------- a coordinate: the current version, and an older one
ADDR_ID = "c7e14b0a5d93f2e861b4a07c3d9e52f18a6b0c4d7e29f3a15b8c6d0e4f7a9b21"
OLD_ID = "5a0e9c3b7d14f2a68e1b5c07d9f3a2e4b6c8d0f1a3e5c7b9d2f4a6c8e0b1d3f5"
D_TAG = "relay-overlap-2026-11"
NADDR = naddr1(30023, S.PUBKEY, D_TAG)
COORD = f"30023:{S.PUBKEY}:{D_TAG}"
COORD_SHORT = f'{d("30023:74b5…9742:")}<wbr>{d(D_TAG)}'       # the coordinate in a sentence: the key cut, the d tag whole
# the article, whole (its signed event carries all of it); the Content block shows its first 4 KB (web.md#event)
ARTICLE = (pathlib.Path(__file__).with_name("article-30023.txt")).read_text().rstrip("\n")
ARTICLE_CUT = ARTICLE.encode()[:4096].decode(errors="ignore").rsplit(" ", 1)[0]


CURRENT_RULE = ("The current version: the highest <code>created_at</code> among the versions stored here; at equal "
                "<code>created_at</code>, the lowest id. A version whose <code>created_at</code> is more than one day after "
                "its arrival (its first sighting) does not compete, so a date in the future never wins.")
ADDR_P = {"relays": 1482, "served": 19, "announced": 0, "absent": 311, "gone": 0, "unknown": 1152,
          "unknown_by_reason": {"not_asked": 1130, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0}}
OLD_P = {"relays": 1482, "served": 16, "announced": 1, "absent": 340, "gone": 0, "unknown": 1125,
         "unknown_by_reason": {"not_asked": 1103, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0}}
# (host, method, first seen) of the two versions: a few rows of each, the rest behind the pager of the sightings
ADDR_SEEN = [("relay.damus.io", "live", "2026-12-01 11:11:00.390", 81520112), ("nos.lol", "live", "2026-12-01 11:11:01.002", 81520140),
             ("relay.primal.net", "live", "2026-12-01 11:11:01.517", 81520166), ("nostr.wine", "live", "2026-12-01 11:11:04.880", 81520201),
             ("relay.nostr.band", "live", "2026-12-01 11:12:10.054", 81520288), ("relay.nostr.bg", "req", "2026-12-01 14:40:12.330", 81548410)]
OLD_SEEN = [("relay.damus.io", "live", "2026-11-24 14:20:00.611", 81060012), ("nos.lol", "live", "2026-11-24 14:20:01.240", 81060057),
            ("relay.primal.net", "live", "2026-11-24 14:20:02.006", 81060081), ("nostr.mom", "req", "2026-11-24 19:02:44.910", 81088230),
            ("offchain.pub", "neg", "2026-11-25 03:15:09.420", 81110117)]


def timeline_data(created, seen, caption, gone=()):
    """The live sightings of an event on its timeline. gone: the hosts that did not return it to a later audit; they
    are absent now, and the strip draws them with the ring."""
    live = [(h, "absent" if h in gone else "served", "live", round((t(f) - created).total_seconds(), 3), None)
            for h, m, f, s in seen if m == "live"]
    return {"presence": True, "origin": "created", "created_at": created, "first_seen": t(seen[0][2]), "rows": live,
            "caption": caption}


LEAN_ID = "c49f2e07b81d4a63f5e09c2b7d18a4e6f30b9c5d2e7a14f8b6c03d9e5a2f40d5"
DEL_ID = "e83b5d1f0a7c92e4b6d8f1a3c5e7b9d0f2a4c6e8b1d3f5a7c9e0b2d4f6a8c1e3"
KIND5 = "7a3e2b9d4c1f08e6a5b3d7c9e1f04a2b6d8c0e3f5a7b9d1c4e6f8a0b2d5c9017"
ENC_ID = hashlib.sha256(b"an encrypted direct message").hexdigest()
LEAN_CREATED = datetime.fromtimestamp(1795874650, UTC)       # 2026-11-28 14:04:10
DEL_CREATED = datetime.fromtimestamp(1795701600, UTC)        # 2026-11-26 14:00:00
ENC_CREATED = datetime(2026, 12, 3, 8, 15, 22, tzinfo=UTC)
LEAN_SEEN = [("relay.damus.io", "live", "2026-11-28 14:04:10.522", 81204331), ("nos.lol", "live", "2026-11-28 14:04:11.108", 81204388),
             ("relay.primal.net", "live", "2026-11-28 14:04:11.730", 81204402), ("nostr.wine", "live", "2026-11-28 14:04:13.901", 81204519),
             ("offchain.pub", "neg", "2026-11-29 03:12:40.115", 81288102)]
# The event that a deletion request marks. Before the request 24 relays had served it. Asked again after the request:
# 19 did not return it (gone, cause deleted), 3 returned it (still served), 2 were not asked since (unknown what they do
# now; their sighting stands, so they count as served).
DEL_SEEN = [("relay.damus.io", "live", "2026-11-26 14:00:00.704", 81130227), ("nostr.wine", "live", "2026-11-26 14:00:02.940", 81130301),
            ("relay.nostr.band", "live", "2026-11-26 14:00:05.118", 81130344), ("eden.nostr.land", "live", "2026-11-26 14:00:09.330", 81130390),
            ("relay.nostr.net", "req", "2026-11-26 19:40:02.510", 81151033)]
DEL_GONE = [("relay.primal.net", "2026-11-26 14:00:01.322", "live", "2026-12-05 02:14:00.000", 81700933),
            ("nos.lol", "2026-11-26 14:00:01.870", "live", "2026-12-05 03:02:00.000", 81701277),
            ("relay.snort.social", "2026-11-26 14:00:02.204", "live", "2026-12-05 09:41:00.000", 81704410)]
DEL_SINCE = (19, 3, 2)                          # since the request: not returned when asked, still served, unknown
DEL_P = {"relays": 1482, "served": 5, "announced": 0, "absent": 399, "gone": 19, "unknown": 1078,
         "unknown_by_reason": {"not_asked": 1047, "refused": 21, "not_provable": 10, "restricted_kind": 0, "removed": 0}}
assert DEL_P["served"] == DEL_SINCE[1] + DEL_SINCE[2] == len(DEL_SEEN) and DEL_P["gone"] == DEL_SINCE[0]
# An encrypted direct message (kind 4: an encrypted kind and a restricted kind). Two relays served it to a reader that
# is no party; on every other relay its presence is unknown, and no audit asks for it again.
ENC_SEEN = [("relay.nostr.band", "live", "2026-12-03 08:15:25.214", 81644120), ("relay.mostr.pub", "req", "2026-12-03 13:02:11.640", 81661904)]
ENC_P = {"relays": 1482, "served": 2, "announced": 0, "absent": 0, "gone": 0, "unknown": 1480,
         "unknown_by_reason": {"not_asked": 0, "refused": 0, "not_provable": 0, "restricted_kind": 1480, "removed": 0}}
for _p in (ADDR_P, OLD_P, DEL_P, ENC_P):
    assert _p["served"] + _p["announced"] + _p["absent"] + _p["unknown"] == _p["relays"]
    assert sum(_p["unknown_by_reason"].values()) == _p["unknown"]
ADDR_CREATED = datetime.fromtimestamp(1796123460, UTC)       # 2026-12-01 11:11:00
OLD_CREATED = datetime.fromtimestamp(1795530000, UTC)        # 2026-11-24 14:20:00
_DEL_LIVE = sorted(DEL_SEEN + [(h, m, f, s) for h, f, m, _, s in DEL_GONE], key=lambda r: r[2])
for _name, _eid, _created, _seen, _gone in (
        ("address-timeline", ADDR_ID, ADDR_CREATED, ADDR_SEEN, ()), ("replaced-timeline", OLD_ID, OLD_CREATED, OLD_SEEN, ()),
        ("lean-timeline", LEAN_ID, LEAN_CREATED, LEAN_SEEN, ()),
        ("deleted-timeline", DEL_ID, DEL_CREATED, _DEL_LIVE, tuple(r[0] for r in DEL_GONE)),
        ("encrypted-timeline", ENC_ID, ENC_CREATED, ENC_SEEN, ())):
    CHARTS[_name] = {"form": "arrival", "src": ["bb.sightings_of(id)"], "api": _name, "asof": S.AS_OF,
                     "data": timeline_data(_created, _seen, "Only the live sightings: their time is the arrival at this host.", _gone)}
    API[_name] = (f"/v1/events/{_eid}/relays",
                  f"SELECT relay_url, first_seen, delay_ms\nFROM bb.sightings_of(id = '{_eid}')\nWHERE method = 'live'\nORDER BY first_seen;")


def small_provenance(eid, p, seen, chart, created, gone=""):
    """The provenance blocks of an event that is not the example: the timeline, the first rows of the sightings and
    the two links to the absent and unknown relays. gone: the block "Not returned when asked again", when
    presence.gone is above 0."""
    path = f"/events/{eid}"
    # one page size on every page of this kind: the first four sightings, the rest behind the pager
    rows = [(h, "announced" if m == "neg" else "served", m, t(f), s) for h, m, f, s in seen][:4]
    shown = p["served"] + p["announced"]
    timeline = W.block("timeline", "Provenance timeline", W.chart(chart),
                       aside=f"x: time after <code>created_at</code>, log scale{SEP}live sightings", h=3)
    pager = ""
    if len(rows) < shown:
        last = rows[-1]                 # the sort key of the last row shown: first seen (ms), then the relay URL
        cur = W.cursor([int(last[3].timestamp() * 1000), url_of(last[0])], f"id={eid}")
        pager = W.pager(f"relays {d(1)} to {d(len(rows))} of {n(shown)}{SEP}ordered by first seen", f"{path}?cursor={cur}",
                        next_text="More sightings")
    seen_b = W.block(
        "seen", seen_on(p['served'], p['announced']),
        sightings_table(rows, later={}, created=created) + pager + more_lists(path, p),
        aside=f"first seen per relay and method{SEP}ordered by first seen", h=3, source=sightings_src(eid))
    return W.group("provenance", "Which relays had it", SIGHTING_INTRO, *([timeline, seen_b] + ([gone] if gone else [])))


DRAFT = ("# Relay overlap, November 2026 (draft)\n\nThis month I counted, for each note of kind 1, how many relays served "
         "it. Notes for the method: take the relays that covered the whole month; leave out a relay that refused "
         "history.\n\n## Results\n\nTo do: the share on one relay only")


def article(eid, created, ins, marks_words, p, seen, chart, json_path, top="", tail_write="", refs=(2, 18, 1, 0), after="",
            text=ARTICLE, size=f"{len(ARTICLE.encode()):,}", versions="current version of 4"):
    """An addressable event, whole: the answer, the content, the facts, the provenance and the signed event."""
    meta = (f'<p class="content-meta"><code>created_at</code> {d(int(created.timestamp()))}{SEP}'
            f"{stamp(created, ms=False)}{SEP}{q(size, 'B')}" + (f", cut at&nbsp;{q(4, 'KB')}" if text is ARTICLE else "") + f"{SEP}"
            f"tags: <code>d</code>, <code>title</code>, <code>published_at</code>, <code>t</code> ×{d(3)}</p>"
            + (f'<p class="more">{a(f"/events/{eid}?content=all", "Show all")} {q(size, "B")}</p>' if text is ARTICLE else ""))
    ans = answer([write_line(3, 4, "2026-10-01", tail_write), presence_part(p, "/events/" + eid),
                  third_line(eid, None, gone_of(p), refs)], answer_src(eid, json_path))
    facts = event_facts(eid=eid, kind=30023, created=int(created.timestamp()), ins=ins, note=None, marks_words=marks_words)
    # kind:pubkey:d: the key breaks 32/32, its colon ends the line, the d tag starts the next one
    k = S.PUBKEY
    facts.insert(3, ("coordinate", f'<span class="id64"><span>30023:{k[:32]}</span><span>{k[32:]}:</span></span>'
                                   f'<wbr>{d(D_TAG)}', versions))
    # the naddr in lines of 32 characters, as an id: every line breaks at the same place on every page
    facts.insert(4, ("naddr", '<span class="d id64 lines">' + "<wbr>".join(f"<span>{NADDR[i:i + 32]}</span>" for i in range(0, len(NADDR), 32))
                     + "</span>"))
    content = W.block("content", "Content", author_line()
                      + stranger(W.esc(ARTICLE_CUT + " …" if text is ARTICLE else text)) + meta,
                      aside=f"plain text{SEP}links not followed" + (f"{SEP}cut at&nbsp;{q(4, 'KB')}" if text is ARTICLE else ""),
                      span=12 if text is ARTICLE else 7,
                      source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{eid}",
                                   sql=f"SELECT content, tags FROM bb.event_by_id(id = '{eid}');"))
    ev = {"id": eid, "pubkey": S.PUBKEY, "created_at": int(created.timestamp()), "kind": 30023,
          "tags": [["d", D_TAG], ["title", text.split("\n", 1)[0].removeprefix("# ")], ["published_at", str(int(created.timestamp()))],
                   ["t", "nostr"], ["t", "relays"], ["t", "statistics"]],
          "content": text, "sig": sig_of(eid)}
    replaced = marks_words == "replaced"
    return (title_of(kind_link(30023, "long-form content"), eid, json_path,
                     extra=["marked replaced"] if replaced else None)
            + top + "\n" + ans + after
            # a long article is taller than the facts: the facts first, then the text over the whole width (its
            # lines keep the measure), so no column stands empty beside it
            + "\n" + (W.grid(facts_block(facts, eid, span=12), content) if text is ARTICLE else W.grid(content, facts_block(facts, eid)))
            + "\n" + small_provenance(eid, p, seen, chart, created)
            + "\n" + W.grid(signed_block(ev, "exactly as stored")))


def seen_description(p, seen=None):
    """The share text of an event page: counts and the day of the data, no content of the event (web.md#share)."""
    return (f"Served by {p['served']:,} and announced by {p['announced']:,} of {p['relays']:,} collected relays at "
            f"{S.AS_OF:%Y-%m-%d}.")


def address_page():
    versions = a(f"/events?kinds=30023&authors={S.NPUB}&%23d={D_TAG}", f'<span class="nowrap">{n(4)} versions stored</span>')
    # the coordinate after the answer about presence, as a note: the same form as the replaced version
    after = "\n" + W.notice("note", "This event is the current version of its coordinate",
                           f'The coordinate {COORD_SHORT} has {versions}. {CURRENT_RULE}')
    body = article(ADDR_ID, ADDR_CREATED, "2026-12-01", "none", ADDR_P, ADDR_SEEN, "address-timeline", f"/v1/events/{NADDR}", top=after,
                   tail_write=f"{SEP}{W.lens('presence', 'unknown', 'not asked', True)} on {n(1)}: {W.relay('wss://nostr.example.org')}")
    return W.Page("event-address.html", f"/events/{NADDR}", "Event 30023:74b5…9742", body, place="Events",
                  json=f"/v1/events/{NADDR}", cli=f"bigbrotr event {COORD}", operator=False, public=True,
                  footer_lines=[at_line(ADDR_ID)], share_title=f"Event {short_text(ADDR_ID)} · kind 30023",
                  description=seen_description(ADDR_P, ADDR_SEEN),
                  state="a coordinate (naddr1 or kind:pubkey:d): the current version")


def replaced_page():
    note = "\n" + W.notice("note", "Replaced by a newer version",
                           f"The coordinate {COORD_SHORT} has a newer version: "
                           f"{a(f'/events/{NADDR}', short_id(ADDR_ID))} of {W.at('2026-12-01 11:11:00Z')}. This page shows the "
                           "version that was asked for by its id, as it was stored.")
    body = article(OLD_ID, OLD_CREATED, "2026-11-24", "replaced", OLD_P, OLD_SEEN, "replaced-timeline", f"/v1/events/{OLD_ID}", top=note,
                   tail_write=f"{SEP}{W.lens('presence', 'unknown', 'not asked', True)} on {n(1)}: {W.relay('wss://nostr.example.org')}",
                   refs=(0, 6, 0, 0), text=DRAFT, size=f"{len(DRAFT.encode()):,}", versions="an older version of 4")
    return W.Page("event-replaced.html", f"/events/{OLD_ID}", f"Event {short_text(OLD_ID)}", body, place="Events",
                  json=f"/v1/events/{OLD_ID}", cli=f"bigbrotr event {OLD_ID}", operator=False, public=True,
                  footer_lines=[at_line(OLD_ID)], share_title=f"Event {short_text(OLD_ID)} · kind 30023",
                  description=seen_description(OLD_P, OLD_SEEN),
                  state="an older version of a coordinate, opened by its id (marks.replaced)")


def short_id(eid):
    return f'<span class="d" title="{eid}">{eid[:4]}…{eid[-4:]}</span>'


def short_text(eid):
    return f"{eid[:4]}…{eid[-4:]}"


# ---------------------------------------------------------------- a kind stored lean
LEAN_PUB = "e2ccf7cf20403f3f2a4a55b328f0de3be38558a7d5f33632fdaaefc726c1c8eb"
LEAN_NPUB = npub1(LEAN_PUB)
NO_LIST = (f'<p class="first">{W.unknown("The author’s relay list of that time is not stored here")} '
           f'<span class="aside-w">(no kind {d(10002)} of <span class="d" lang="">sato</span> held at <code>created_at</code> among '
           "the versions stored here)</span></p>")


def lean_page():
    created = int(LEAN_CREATED.timestamp())
    ev = {"id": LEAN_ID, "pubkey": LEAN_PUB, "created_at": created, "kind": 7,
          "tags": [["e", S.EID], ["p", S.PUBKEY]], "content": None, "sig": sig_of(LEAN_ID)}
    note = W.notice("note", f"Content not kept for kind {d(7)} (level {d('lean')})",
                    "The id and the signature were checked at admission, on the full event.",
                    f"Kept: <code>id</code>, <code>pubkey</code>, <code>kind</code>, <code>created_at</code>, "
                    f"<code>tags</code>, <code>sig</code>; content length {q(2, 'B')}. This event cannot be served back as a "
                    "valid Nostr event.")
    tags = tags_table(ev["tags"]) + W.say(f"A reaction to event {a(EV_PATH, d(SHORT))}, a note by <span class=\"d\" lang=\"\">{W.esc(S.NAME)}</span>.")
    content = W.block("content", "Content",
                      author_line(name="sato", npub=LEAN_NPUB, nip05=None, pubkey=LEAN_PUB)
                      + W.say(W.unknown("content not kept for kind 7") + ' (<code>"7" = "lean"</code>).')
                      + f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}'
                        f"{stamp(LEAN_CREATED, ms=False)}{SEP}tags: <code>e</code>, <code>p</code></p>"
                      + tags,
                      aside=f"level {d('lean')}", span=7,
                      source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{LEAN_ID}",
                                   sql=f"SELECT level, content, tags FROM bb.event_by_id(id = '{LEAN_ID}');"))
    facts = event_facts(eid=LEAN_ID, kind=7, created=created, level="lean", note=None, npub=LEAN_NPUB)
    lean_p = {"relays": 1482, "served": 9, "announced": 1, "absent": 402, "gone": 0, "unknown": 1070,
              "unknown_by_reason": {"not_asked": 1048, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0}}
    ans = answer([NO_LIST, presence_part(lean_p, f"/events/{LEAN_ID}"), third_line(LEAN_ID, None, 0, (0, 0, 0, 0))],
                 answer_src(LEAN_ID))
    body = (title_of(kind_link(7, "reaction"), LEAN_ID, f"/v1/events/{LEAN_ID}", level="lean")
            + "\n" + note + "\n" + ans
            + "\n" + W.grid(content, facts_block(facts, LEAN_ID))
            + "\n" + small_provenance(LEAN_ID, lean_p, LEAN_SEEN, "lean-timeline", LEAN_CREATED)
            + "\n" + W.grid(signed_block(ev, "as stored, not a valid Nostr event", not_kept="<code>content</code> (level "
                                         "<code>lean</code>): the document gives <code>null</code>.")))
    return W.Page("event-lean.html", f"/events/{LEAN_ID}", f"Event {short_text(LEAN_ID)}", body, place="Events",
                  json=f"/v1/events/{LEAN_ID}", cli=f"bigbrotr event {LEAN_ID}", operator=False, public=True,
                  footer_lines=[at_line(LEAN_ID)], share_title=f"Event {short_text(LEAN_ID)} · kind 7",
                  description=seen_description(lean_p, LEAN_SEEN), state="a kind stored lean: content not kept")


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
              sql=f"SELECT id, insert_day\nFROM bb.event_by_id(id = '{UNREC_ID}');"))
    facts = event_facts(eid=UNREC_ID, created=created, ins="2026-03-14", provenance="off", note=None)
    facts[-1] = ("provenance", d("off"), f"for the insert days {W.day('2026-02-01')} to {W.day('2026-03-31')}")
    meta = f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}{stamp(datetime.fromtimestamp(created, UTC), ms=False)}{SEP}no tags</p>'
    content = W.block("content", "Content", author_line() + stranger(W.esc(text), fonts=False) + meta,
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
    body = (title_of(kind_link(1, "text note"), UNREC_ID, f"/v1/events/{UNREC_ID}")
            + "\n" + ans + "\n" + W.grid(content, facts_block(facts, UNREC_ID)) + "\n" + prov
            + "\n" + W.grid(signed_block(ev, "exactly as stored")))
    return W.Page("event-unrecorded.html", f"/events/{UNREC_ID}", f"Event {short_text(UNREC_ID)}", body, place="Events",
                  json=f"/v1/events/{UNREC_ID}", cli=f"bigbrotr event {UNREC_ID}",
                  state="a token holder: provenance off for the insert period of the event")


# ---------------------------------------------------------------- an event that a deletion request marks
REQUEST_AT = "2026-12-04 10:12Z"            # deletion_request.created_at of the event document, to the minute
DEL_TEXT = "Testing the outbox numbers on a fresh key. Please ignore, I will delete this."


def deletion_block(span=12):
    """The deletion request that marks the event (marks.deletion_requested, deletion_request {id, created_at}): when,
    by which kind 5 event, and the presence of the page split at the time of the request. The page says "asked to
    delete", never "deleted": the event is on the page."""
    gone, kept, unk = DEL_SINCE
    since = W.inline([f"{a('#gone', 'not returned when asked')} by {n(gone)} relays",
                      f"{a('#seen', 'still served')} by {n(kept)}", f"unknown {n(unk)}"], "since")
    # deletion_request {id, created_at} is a field that api.md does not hold yet (web.md#words)
    return W.provisional("deletion_request") + W.block("deletion", "The author asked to delete this event",
                   W.say(f"On {W.at(REQUEST_AT)}, with the kind {d(5)} event {a('/events/' + KIND5, short_id(KIND5))}: a "
                         "deletion request of the same author that names this event (NIP-09). Since then:")
                   + since
                   + W.cap(f"The {n(gone + kept + unk)} relays that had served the event before the request. “Unknown”: "
                           "not asked again since the request. A relay that still serves the event may never have "
                           "received the request."),
                   aside="deletion requested", span=span,
                   source=W.src(["bb.event_by_id(id)", "bb.transition", "bb.presence_of(id, at)"], json=f"/v1/events/{DEL_ID}",
                                sql=f"SELECT relay_url, change, at, session\nFROM bb.transition\n"
                                    f"WHERE created_at = {int(DEL_CREATED.timestamp())} AND id = '{DEL_ID}'\n"
                                    "  AND at >= '2026-12-04 10:12:40'\nORDER BY at;"))


def deleted_parts():
    """The parts that the two forms of the marked event share: the answer and the provenance."""
    absent = [W.relay("wss://nos.lol"), W.relay("wss://relay.primal.net"), W.relay("wss://nostr.example.org")]
    ans = answer([write_line(1, 4, "2026-10-01", f"{SEP}{W.lens('presence', 'absent', 'absent', True)} as of "
                                                 f"{W.day('2026-12-05')} on {n(3)}: " + ", ".join(absent)),
                  presence_part(DEL_P, "/events/" + DEL_ID),
                  third_line(DEL_ID, None, DEL_P["gone"], (1, 4, 0, 0), cause="removal cause <code>deleted</code>")],
                 answer_src(DEL_ID))
    cause = f"<code>deleted</code>: after the request {a('/events/' + KIND5, short_id(KIND5))}"
    last = DEL_GONE[-1]
    cur = W.cursor([int(t(last[3]).timestamp() * 1000), url_of(last[0])], f"id={DEL_ID}&presence=absent")
    gone = gone_block(DEL_ID, int(DEL_CREATED.timestamp()),
                      [(h, f, m, at_, s, "gone", cause) for h, f, m, at_, s in DEL_GONE], DEL_P["gone"], span=12,
                      pager=W.pager(f"relays {d(1)} to {d(len(DEL_GONE))} of {n(DEL_P['gone'])}{SEP}ordered by the time of the audit",
                                    f"/events/{DEL_ID}?presence=absent&cursor={cur}", next_text="More relays"))
    prov = small_provenance(DEL_ID, DEL_P, DEL_SEEN, "deleted-timeline", DEL_CREATED, gone=gone)
    return ans, prov


def deletion_requested_page():
    """A token holder: the event stays in the record with every field, and the block of the request stands under the
    answer."""
    created = int(DEL_CREATED.timestamp())
    ev = {"id": DEL_ID, "pubkey": S.PUBKEY, "created_at": created, "kind": 1, "tags": [["t", "test"]], "content": DEL_TEXT,
          "sig": sig_of(DEL_ID)}
    ans, prov = deleted_parts()
    facts = event_facts(eid=DEL_ID, created=created, ins="2026-11-26", note=None, marks_words="deletion requested")
    meta = (f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}{stamp(DEL_CREATED, ms=False)}'
            f"{SEP}{q(len(DEL_TEXT.encode()), 'B')}{SEP}tags: <code>t</code></p>" + tags_table(ev["tags"]))
    body = (title_of(kind_link(1, "text note"), DEL_ID, f"/v1/events/{DEL_ID}", extra=["marked deletion requested"])
            + "\n" + ans + "\n" + W.grid(deletion_block())
            + "\n" + W.grid(content_block(DEL_TEXT, meta, eid=DEL_ID), facts_block(facts, DEL_ID))
            + "\n" + prov + "\n" + W.grid(signed_block(ev, "exactly as stored")))
    return W.Page("event-deletion-requested.html", f"/events/{DEL_ID}", f"Event {short_text(DEL_ID)}", body, place="Events",
                  json=f"/v1/events/{DEL_ID}", cli=f"bigbrotr event {DEL_ID}", footer_lines=[at_line(DEL_ID)],
                  state="a token holder: an event that a deletion request marks, with what followed the request")


def deleted_public_page():
    """An anonymous reader in public mode: the metadata and the mark, without content, tags and signature."""
    created = int(DEL_CREATED.timestamp())
    ans, prov = deleted_parts()
    facts = event_facts(eid=DEL_ID, created=created, ins="2026-11-26", note=None, marks_words="deletion requested")
    facts = [r for r in facts if r[0] not in ("signature",)]
    facts.append(("content, tags, signature", "not shown: the author asked to delete the event", None, True))
    # the Content block keeps its place, so the page has the layout of every event page
    withheld = W.block("content", "Content",
                       W.say("<b>Not shown</b>: the author asked to delete this event. In public mode the content, the tags "
                             "and the signature of such an event are not served; its id, its marks and its sightings "
                             "stay."), span=7,
                       source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{DEL_ID}",
                                    sql=f"SELECT deletion_requested FROM bb.event_by_id(id = '{DEL_ID}');"))
    body = (title_of(kind_link(1, "text note"), DEL_ID, f"/v1/events/{DEL_ID}", checks=False,
                     extra=["marked deletion requested"])
            + "\n" + ans + "\n" + W.grid(deletion_block())
            + "\n" + W.grid(withheld, facts_block(facts, DEL_ID, span=5)) + "\n" + prov)
    return W.Page("event-deleted-public.html", f"/events/{DEL_ID}", f"Event {short_text(DEL_ID)}", body, place="Events",
                  json=f"/v1/events/{DEL_ID}", operator=False, public=True, footer_lines=[at_line(DEL_ID)],
                  share_title=f"Event {short_text(DEL_ID)} · kind 1", description=seen_description(DEL_P, DEL_SEEN),
                  state="an anonymous reader, public mode: an event marked by a deletion request shows its metadata and the mark")


# ---------------------------------------------------------------- an encrypted kind; a withheld kind for an anonymous reader
ENC_TO = hashlib.sha256(b"the receiver of the direct message").hexdigest()
ENC_BYTES = 412


def encrypted_parts():
    asked = f"not asked again: no audit runs for a restricted kind"
    delay = delay_words("live", t(ENC_SEEN[0][2]), ENC_CREATED)
    ans = answer([NO_LIST, presence_part(ENC_P, "/events/" + ENC_ID, restricted=True),
                  third_line(ENC_ID, delay, 0, (0, 0, 0, 0), asked=asked)], answer_src(ENC_ID))
    prov = small_provenance(ENC_ID, ENC_P, ENC_SEEN, "encrypted-timeline", ENC_CREATED)
    return ans, prov


def encrypted_page():
    """A token holder: an encrypted kind. The ciphertext is not kept at level lean; the id, the time, the tags and the
    signature are. Kind 4 is also a restricted kind: relays serve it only to the keys it names, so its absence is
    never claimed."""
    created = int(ENC_CREATED.timestamp())
    ev = {"id": ENC_ID, "pubkey": LEAN_PUB, "created_at": created, "kind": 4, "tags": [["p", ENC_TO]], "content": None,
          "sig": sig_of(ENC_ID)}
    ans, prov = encrypted_parts()
    content = W.block("content", "Content",
                      author_line(name="sato", npub=LEAN_NPUB, nip05=None, pubkey=LEAN_PUB)
                      + W.say(f"<b>Encrypted kind.</b> The ciphertext is not kept (level <code>lean</code>). Kept: "
                              "<code>id</code>, <code>pubkey</code>, <code>kind</code>, <code>created_at</code>, "
                              f"<code>tags</code>, <code>sig</code>, content length {q(ENC_BYTES, 'B')}. BigBrotr never "
                              "decrypts.")
                      + f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}{stamp(ENC_CREATED, ms=False)}'
                        f"{SEP}tags: <code>p</code></p>" + tags_table(ev["tags"]),
                      aside=f"level {d('lean')}", span=7,
                      source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{ENC_ID}",
                                   sql=f"SELECT level, content_len, tags FROM bb.event_by_id(id = '{ENC_ID}');"))
    facts = event_facts(eid=ENC_ID, kind=4, created=created, level="lean", ins="2026-12-03", note=None, npub=LEAN_NPUB)
    body = (title_of(kind_link(4, "encrypted direct message"), ENC_ID, f"/v1/events/{ENC_ID}", level="lean",
                     extra=["encrypted kind", "restricted kind"])
            + "\n" + ans + "\n" + W.grid(content, facts_block(facts, ENC_ID)) + "\n" + prov
            + "\n" + W.grid(signed_block(ev, "as stored, not a valid Nostr event", not_kept="<code>content</code>, the "
                                         "ciphertext (level <code>lean</code>): the document gives <code>null</code>.")))
    return W.Page("event-encrypted.html", f"/events/{ENC_ID}", f"Event {short_text(ENC_ID)}", body, place="Events",
                  json=f"/v1/events/{ENC_ID}", cli=f"bigbrotr event {ENC_ID}", footer_lines=[at_line(ENC_ID)],
                  state="a token holder: an encrypted and restricted kind (kind 4), the ciphertext not kept")


def withheld_page():
    """An anonymous reader in public mode opens an event of a withheld kind by its id: the marked form. Its metadata
    and the words "listed for the operator only", without content, tags and signature (web.md#withheld). Which relays
    had it is detail per relay of a withheld kind: a token holder sees it, an anonymous reader does not."""
    created = int(ENC_CREATED.timestamp())
    note = W.notice("note", f"Kind {d(4)} is a withheld kind: {S.WITHHELD_WORDS}",
                    f"The encrypted and the restricted kinds are withheld, {n(len(S.WITHHELD_KINDS))} kinds "
                    "(<code>anonymous.withheld_kinds</code> of <code>/v1/meta</code>). In public mode this page shows the "
                    "metadata of such an event: not its content, tags or signature, and not the relays that had it. No "
                    f"page lists such events. A token holder sees all: {a('/login', 'operator login')}.")
    facts = event_facts(eid=ENC_ID, kind=4, created=created, level="lean", ins="2026-12-03", note=None, npub=LEAN_NPUB)
    facts = [r for r in facts if r[0] not in ("signature", "provenance")]
    facts.append(("content, tags, signature", f"not shown: {S.WITHHELD_WORDS}", None, True))
    facts.append(("which relays had it", f"not shown: {S.WITHHELD_WORDS}", None, True))
    withheld = W.block("content", "Content",
                       W.say(f"<b>Not shown</b>: {S.WITHHELD_WORDS}. In public mode the content, the tags and the signature "
                             "of an event of a withheld kind are not served; its id, its kind and its time stay."), span=7,
                       source=W.src(["bb.event_by_id(id)"], json=f"/v1/events/{ENC_ID}",
                                    sql=f"SELECT kind, level FROM bb.event_by_id(id = '{ENC_ID}');"))
    prov = W.group("provenance", "Which relays had it", "",
                   W.block("held", "Sightings", W.say(f"<b>Not shown</b>: {S.WITHHELD_WORDS}. The sightings of an event of a "
                                                      "withheld kind are detail per relay. An anonymous reader gets the count "
                                                      "of such a kind over all collected relays together, for a day or a month "
                                                      f"that has ended: {a('/kinds/4', 'the page of the kind')}."),
                           h=3, source=W.src([], json=f"/v1/events/{ENC_ID}/relays",
                                             words="<code>anonymous.withheld_kinds</code> of <code>/v1/meta</code>", pg=True)))
    body = (title_of(kind_link(4, "encrypted direct message"), ENC_ID, f"/v1/events/{ENC_ID}", level="lean", checks=False,
                     extra=[S.WITHHELD_WORDS])
            + "\n" + W.provisional("anonymous.withheld_kinds", "missing token_required")
            + note + "\n" + W.grid(withheld, facts_block(facts, ENC_ID, span=5)) + "\n" + prov)
    return W.Page("event-withheld.html", f"/events/{ENC_ID}", f"Event {short_text(ENC_ID)}", body, place="Events",
                  json=f"/v1/events/{ENC_ID}", operator=False, public=True,
                  share_title=f"Event {short_text(ENC_ID)} · kind 4",
                  description=f"An event of kind 4, a withheld kind: {S.WITHHELD_WORDS}.",
                  state="an anonymous reader, public mode: an event of a withheld kind opened by its id: its metadata, "
                        "listed for the operator only")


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


# the last line of a 404 of an event, for a reader who followed a link: a fact that says why the event can be missing
NOT_HERE = (f"An event that none of {a('/relays', 'the relays this installation collects from')} served is not here.")


def not_found_page():
    body = (W.title("Event", W.ident(MISS_ID), json=f"/v1/events/{MISS_ID}")
            # an anonymous reader who followed a link: no command to type; the box under the note takes another id
            + "\n" + W.notice("note", nothing("No event with this id in the record"),
                              "No event with this id is stored in this installation, and the id index is complete.",
                              "Paste another id in the box under this note.", last=NOT_HERE)
            + "\n" + W.ubox(MISS_ID)
            + "\n" + W.cap(f"HTTP {d(404)} <code>not-found</code>{SEP}{a('/relays', 'Relays collected here')}"))
    return W.Page("event-not-found.html", f"/events/{MISS_ID}", "Not found", body, place="Events",
                  json=f"/v1/events/{MISS_ID}", status=404, operator=False, public=True,
                  state="404 not-found, an anonymous reader who followed a link: the index is complete")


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
                       sql=f"SELECT relay_url, method, import_id, first_seen\nFROM bb.sightings_of(id = '{IMP_ID}')\nORDER BY first_seen;"))
    facts = event_facts(eid=IMP_ID, created=created, ins="2026-03-14", note=None)
    facts = [r for r in facts if r[0] != "provenance"]
    facts.append(("import", f"imported from <code>{IMP_SRC}</code> on {W.day('2026-03-14')}",
                  f"import {d(1)} (<code>import_id</code>): never a sighting of this installation", True))
    # a served answer from an import says "imported"; the import is named once, in the head of the block (data.md)
    rows = [[W.relay(url_of(h)), W.lens("presence", "served") + f'{SEP}<span class="words">imported</span>', d(m), stamp(t(f))]
            for h, m, f in IMP_SEEN]
    seen = W.block("seen", f"Seen in the import on {n(len(IMP_SEEN))} relays",
                   W.table([C("Relay", "key"), C("Presence", "state", r=True), C("Method", "val"), C("First seen", "time")],
                           rows, size="mid")
                   + W.cap("The times are those of the exporting installation, as it recorded them."),
                   aside=f"import {d(1)}, from <code>{IMP_SRC}</code>", h=3,
                   source=W.src(["bb.sightings_of(id)"], json=f"/v1/events/{IMP_ID}/relays",
                                sql=f"SELECT relay_url, method, import_id, first_seen\nFROM bb.sightings_of(id = '{IMP_ID}')\nORDER BY first_seen;"))
    text = "Notes from the relay operators call: retention windows differ more than we thought."
    ev = {"id": IMP_ID, "pubkey": S.PUBKEY, "created_at": created, "kind": 1, "tags": [], "content": text,
          "sig": sig_of(IMP_ID)}
    content = content_block(text,
                            f'<p class="content-meta"><code>created_at</code> {d(created)}{SEP}'
                            f"{stamp(datetime.fromtimestamp(created, UTC), ms=False)}{SEP}tags: none</p>", eid=IMP_ID)
    body = (title_of(kind_link(1, "text note"), IMP_ID, f"/v1/events/{IMP_ID}")
            + "\n" + note + "\n" + ans
            + "\n" + W.grid(content, facts_block(facts, IMP_ID))
            + "\n" + W.group("provenance", "Which relays had it", "Only what the import says.", seen)
            + "\n" + W.grid(signed_block(ev, "exactly as stored")))
    return W.Page("event-imported.html", f"/events/{IMP_ID}", f"Event {short_text(IMP_ID)}", body, place="Events",
                  json=f"/v1/events/{IMP_ID}", cli=f"bigbrotr event {IMP_ID}",
                  disabled={"Coverage": "not collected: this installation only imports"},
                  state="a token holder: imported data only")


def pages():
    return [event_page(), list_page("event-absent.html", "absent"), list_page("event-unknown.html", "unknown"),
            address_page(), replaced_page(), lean_page(), unrecorded_page(), deletion_requested_page(), deleted_public_page(),
            encrypted_page(), withheld_page(), index_incomplete_page(), not_found_page(), imported_page()]
