"""Status (`/status`, operator): what the installation does now, and what its operator must do (web.md#status). It reads
PostgreSQL, so it answers when ClickHouse is down.

The order of the page: the verdict, large, with its first reason and its fix; each alert that fires, with its value and
its fix; how the installation went, as four charts of `/v1/status/hours`; then every number of now, in closed parts with
the names of `bigbrotr status <part>`, the first of them the summary: the first screen of the command, the same lines in
the same order with the same words (cli.md#status). In the first minutes the summary is open, over the charts.

Files: status.html (a healthy installation), status-paused.html (`/status?refresh=off`: no script, "refresh paused"),
status-fail.html (a stale role and a critical alert), status-store-down.html (ClickHouse does not answer),
status-first-start.html (the first minutes of a new installation).
"""
import re
from datetime import datetime, timedelta, timezone

import sample as S
import web as W
from web import SEP, a, d, n, q


def facts(rows, cls=""):
    """Facts whose values are words with values in them: the words in the text face, each value in mono (W.d, W.q)."""
    return W.facts([(r[0], r[1], r[2] if len(r) > 2 else None, True) for r in rows], cls=cls)


def first_start_block():
    """The first-start list: the summary of the status page in the first minutes, the same text as
    `bigbrotr status` (web.md#status)."""
    items = [
        (W.mark("ok", "done"), ["ClickHouse reachable" + SEP + "migrations applied" + SEP + "users <code>reader</code> and "
                                "<code>reader_public</code> exist"]),
        (W.mark("ok", "done"), [f"PostgreSQL reachable{SEP}migrations applied{SEP}relay registry has {n(50)} relays (seed list)"]),
        (W.mark("ok", "done"), [f"<code>collect</code> running since {d('10:41:04Z')}{SEP}memory {q('1.64', 'GB')} of "
                                f"{q(7, 'GB')} (the computed need {q('6.1', 'GB')}, rounded up)"]),
        (_half(), [f"Connecting{SEP}{n(41)} of {n(50)} relays connected",
                   f"<code>wss://relay.primal.net</code>: TLS handshake, attempt {d(2)}"]),
        (_half(), [f"History queued for {n(50)} relays{SEP}window from <code class=\"nowrap\">since = \"all\"</code>",
                   f"starts when live is stable (about {q(1, 'min')})"]),
        (W.mark("ok", "done"), [f"<code>census</code> running{SEP}open and read checks every {q(30, 'min')}{SEP}candidates from "
                                "events are validated as they arrive"]),
        (W.mark("ok", "done"), ["Provenance on (<code>provenance = \"all\"</code>): each event will show which relays had it "
                                "and when."]),
        (_ring(), [f"setup: backup <code>none</code>{SEP}notify <code>off</code>{SEP}heartbeat <code>off</code>",
                   "These do not change the verdict; alerts reach nobody outside this page. Set "
                   "<code>BIGBROTR_BACKUP_URL</code>, write the secret files <code>notify_url</code> and "
                   "<code>heartbeat_url</code> (<a href=\"https://bigbrotr.com/docs/0.6/monitoring\">monitoring</a>), then "
                   "<code>bigbrotr config check</code>, <code>bigbrotr config env</code> and <code>docker compose up -d</code>."]),
    ]
    body = (f'<p class="verdict-big">{W.lens("verdict", "ok")}</p>' + W.lede("No events stored yet. Live subscriptions are open; the first events usually arrive within seconds "
                   f"and become queryable about {d(2)} to {q(4, 's')} after they arrive (one write epoch plus indexing).")
            + W.marks(items)
            + facts([("What you asked for", f"relays <code>discovered</code>{SEP}store <code>full</code>{SEP}encrypted "
                        f"<code>lean</code>{SEP}<span class=\"nowrap\">since <code>all</code></span>{SEP}memory <code>computed</code>", None, True)])
            + '<p class="ways">From a terminal:<code>bigbrotr status --watch</code><code>bigbrotr relay list</code>'
              '<code>bigbrotr config check</code></p>'
            + W.cap("No fake zeros: a count that is not known yet shows “—”."))
    head = "Welcome. Collection has started."             # the words of web.md#status
    return W.block("first-start", head, body, aside=f"started {q(26, 's')} ago",
                   source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True,
                                when=W.at("2026-12-09 10:41:30Z")))


def _half():
    return W.signs.use("lens-half", "lens") + '<span class="sr">in progress</span>'


def _ring():
    return W.signs.use("lens-ring", "lens") + '<span class="sr">not set up</span>'


# ---------------------------------------------------------------- the status document of this moment
# bigbrotr.status/1 as of 2026-12-09 10:42:10 UTC, on the installation of sample.py: the relays, the health counts
# and the version are those of every other page.
NOW = "2026-12-09 10:42:10Z"
ROWS = W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True, when=W.at(NOW))
ALERT_ROWS = W.src(["PostgreSQL: alert_state"], json="/v1/status", pg=True, when=W.at(NOW))
LIVE, BACKOFF, CONNECTING = 1_341, 125, 4            # live.socket of the collected relays: connected, backoff, probe
assert LIVE + BACKOFF + CONNECTING + S.PAUSED + S.REFUSING == S.COLLECTED
DONE = 1_211                                         # relays.history_done: nothing is left to ask them
BEGUN = 598                                          # relays.history_begun: they had a history session, and a part is left
SEEN = (1_284_118_402, 9_412_770_118, 1_702)         # seen: events, sightings, the relays that gave them
# A mark that flags one value stands last on its line (cli.md#first-screen); for a screen reader it is its word, as
# in a pipe: "warning", "error".
BANG = W.mark("warn", "warning")
CROSS = W.mark("err", "error")


def t(s):
    """A time of today, UTC, in the form of web.md#conventions."""
    return d(s + "Z")


def sev(severity):
    """The severity of an alert: a mark and its word; the word stays in ink."""
    return W.mark("err" if severity == "critical" else "warn") + f"<code>{severity}</code>"


def alert(name):
    """An alert name links to its documentation anchor: the name with hyphens (flow.md#alerts)."""
    anchor = re.sub(r"(?<!^)(?=[A-Z])", "-", name).lower()
    return f'<a class="nowrap" href="{W.doc("alerts#" + anchor)}"><code>{name}</code></a>'


def cmd(*commands):
    """Commands that a reader copies: one click selects a command whole."""
    return SEP.join(f'<code class="sel nowrap">{W.esc(c)}</code>' for c in commands)


def refresh(paused=False):
    """The refresh control: text and one link. The page that "pause" opens loads no script (WCAG 2.2.2)."""
    if paused:
        return f'refresh paused{SEP}{a("/status", "resume")}'
    return f'refreshes every {q(10, "s")}{SEP}{a("/status?refresh=off", "pause")}'


def title(when=NOW, paused=False):
    return W.title("Status", sub=[
        f"as of {d(when[11:])}", refresh(paused), "the same document as <code>bigbrotr status</code>"])


def verdict_line(state, reason=None, why=None, fix=None):
    """The ten-second answer: the verdict, its first reason and that reason's fix (api.md#res-status)."""
    r = f' <code class="reason">{reason}</code>' if reason else ""
    out = f'<p class="verdict-big">{W.lens("verdict", state)}{r}</p>'
    if why:
        out += f'<p class="verdict-why">{why}</p>'
    if fix:
        out += f'<p class="verdict-fix">fix: {cmd(*fix)}</p>'
    return f'<section class="verdict-s" aria-label="The verdict">{out}</section>'


# ---------------------------------------------------------------- the first block: the first screen of `bigbrotr status`
def screen(rows):
    """The lines of the first screen. rows: (name, state or None, [lines]). A role has its state first, in its own
    column, as on the terminal; every other line starts where the state starts."""
    out = ['<dl class="facts screen">']
    for name, state, lines in rows:
        ls = "<ul>" + "".join(f"<li>{x}</li>" for x in lines) + "</ul>"
        if state is None:
            out.append(f'<dt>{name}</dt><dd class="w">{ls}</dd>')
        else:
            out.append(f'<dt><code>{name}</code></dt><dd class="w role"><span class="st">{state}</span>{ls}</dd>')
    return "".join(out) + "</dl>"


def version_line(up=f"{q(6, 'd')} {q(3, 'h')}", when=NOW, cfg=None):
    return (f'<p class="say screen-v">bigbrotr {d(W.VERSION_MARK)}{SEP}up {up}{SEP}config {d(cfg or S.CONFIG)}'
            f'{SEP}{W.at(when[:16])}</p>')


SETUP = ("setup", None, [f'heartbeat <code>off</code>{SEP}how: <a href="{W.doc("setup")}">the setup page</a>'])
HEALTH_LINE = SEP.join(f"{w} {n(S.HEALTH[w])}" for w in ("up", "down")) + f"{SEP}refuse {n(S.REFUSING)}"
TODAY, YESTERDAY = 1_337_204, 3_002_118            # the new events of the two UTC days: 34.7 a second


def seen_lines(events=SEEN[0], sightings=SEEN[1], today=TODAY, last=None):
    """The two lines of `seen`: what collect has written since the first start, rounded with "about" as the terminal
    rounds it (a repeated body counts until a merge removes it), then the relays and the new events of the two days.
    last: a third line, when the row of the writer is not current."""
    return [f"about {W.big(events)} events{SEP}{W.big(sightings)} sightings",
            f"from {n(SEEN[2])} relays{SEP}today {W.big(today)} events new{SEP}yesterday {W.big(YESTERDAY)}"] + ([last] if last else [])
BACKUP_OK = f"<code>s3</code>{SEP}last ok {q(7, 'h')} {q(42, 'min')} ago{SEP}verified {n(41)} of {n(112)} partitions"
ENDED = f'{alert("LiveLagHigh")} {d("03:30")} → {d("03:36Z")}'


def summary(rows, when=NOW, tail="", source=None, up=None):
    """The first block. The source line is the status rows: it is the same document as the command."""
    # verdict, setup, version, then the roles (cli.md#status); with no gap there is no setup line
    setup, rest = ([r for r in rows if r[0] == "setup"], [r for r in rows if r[0] != "setup"])
    body = ((screen(setup) if setup else "") + (version_line(when=when) if up is None else version_line(up, when))
            + screen(rest) + tail)
    return W.closed("summary", "Summary", body + (source or ROWS), "the first screen of <code>bigbrotr status</code>")


def ok_rows():
    return [
        SETUP,
        ("collect", W.lens("role_state", "running"), [
            f"{n(LIVE)} of {n(S.COLLECTED)} relays live{SEP}{n(BACKOFF)} in backoff",
            f"{n(S.PAUSED)} waiting (rate limit){SEP}{n(S.REFUSING)} refuse this installation",
            f"{d('34.7')} events/s new{SEP}live {q('3.4', 's')} behind (p95)"]),
        ("census", W.lens("role_state", "running"), [f"last check {q(2, 'min')} ago", HEALTH_LINE]),
        ("maintain", W.lens("role_state", "idle"), [f"next: backup in {q(16, 'h')} {q(18, 'min')}{SEP}verify in {q(16, 'h')} {q(48, 'min')}"]),
        ("seen", None, seen_lines()),
        ("history", None, [f"{n(DONE)} of {n(S.COLLECTED)} relays done, {n(BEGUN)} begun{SEP}about {q(9, 'days')} left"]),
        ("disk", None, [f"{q(412, 'GB')} used{SEP}{q('3.19', 'TB')} free on <code>./data</code>{SEP}about {q(6, 'years')} left"]),
        ("backup", None, [BACKUP_OK]),
        ("alerts", None, [f"none{SEP}ended in the last 24 h: {ENDED}"]),
        ("notify", None, [f"<code>on</code>{SEP}heartbeat <code>off</code>"]),
    ]


# ---------------------------------------------------------------- how it went: /v1/status/hours
HOURS = [datetime(2026, 12, 8, 11, tzinfo=timezone.utc) + timedelta(hours=i) for i in range(24)]
OUT = range(7, 9)              # two hours with no row: the host was off
HOUR_GAP = (HOURS[7], HOURS[9], "not recorded")
MOVED = [
    ("new-events", "New events", "k", [round(118 + 9.3 * ((i * 7) % 5 - 2) + (21 if 5 <= i <= 10 else 0), 1) for i in range(23)] + [124.9], None),
    ("live-delay", "From the relay to this page", "s", [3.2, 3.3, 3.2, 3.5, 3.4, 3.3, 3.6, 0, 0, 3.4, 3.3, 3.2, 3.4, 3.3, 3.5, 3.6, 5.8, 3.7, 3.4, 3.3, 3.2, 3.4, 3.3, 3.4],
     "The time from the receipt of a live event to its row in the database, which every page reads: 95 of 100 events were faster. "
     "History that is read later is not in it."),
    ("free-disk", "Free disk", "GB", [round(3_191.4 - .06 * i, 1) for i in range(23)] + [3_190.0], None),
    ("collect-memory", "Memory of collect", "GB", [1.9, 1.9, 2.0, 2.0, 2.1, 2.1, 2.1, 0, 0, 1.2, 1.6, 1.8, 1.9, 2.0, 2.0, 2.1, 2.2, 2.1, 2.1, 2.0, 2.1, 2.1, 2.1, 2.1], None),
]


def moved_chart(cid, name, unit, values, gaps, api="status-hours"):
    points = [(t_, None if any(a_ <= t_ < b for a_, b, _ in gaps) else v) for t_, v in zip(HOURS, values)]
    return {"form": "series", "src": ["PostgreSQL: status_hour"], "api": api, "asof": S.AS_OF,
            "data": {"series": [("all", points)], "gaps": gaps, "unit": unit, "what": name, "bucket": 3600,
                     "y": f"{name}, {'thousands an hour' if unit == 'k' else unit}",
                     "t0": HOURS[0], "t1": HOURS[-1] + timedelta(hours=1), "ticks_h": 6, "caption": "One row an hour."}}


CHARTS = {f"status-{cid}": moved_chart(cid, name, unit, values, [HOUR_GAP]) for cid, name, unit, values, _ in MOVED}
# the first hour of a new installation: one row, and nothing before it
CHARTS |= {f"status-{cid}-first": moved_chart(cid, name, unit, [round(v / 20, 1) if cid == "new-events" else v for v in values], [(HOURS[0], HOURS[-1], "not recorded")])
           for cid, name, unit, values, _ in MOVED}
API = {"status-hours": ("/v1/status/hours?last=day", None)}


def movement(mode="ok"):
    """How the installation went: the rows that maintain writes each hour. An hour with no row is a gap."""
    spans = [("24 hours", "/status", True), ("30 days", "/status?last=month", False), ("13 months", "/status?last=all", False)]
    cells = "".join(
        f'<section id="{cid}" aria-labelledby="h-{cid}"><div class="title"><h3 id="h-{cid}">{name}</h3>'
        + (W.info(cid, name, words) if words else "") + "</div>" + W.chart(f"status-{cid}" + ("-first" if mode == "first" else "")) + "</section>"
        for cid, name, _, _, words in MOVED)
    return W.block("movement", "Over time", W.choices(("Period", spans)) + f'<div class="moved">{cells}</div>')


# ---------------------------------------------------------------- firing: what to do, directly under the verdict
FIRING_COLS = [W.C("Alert", "key"), W.C("Severity", "val", r=True), W.C("Since", "time"), W.C("Value", "words", br=True),
               W.C("Fix", "words", br=True)]


def firing_block(rows):
    """The line `alerts` of the first screen when the verdict is not ok: it stands under the verdict. rows: (name,
    severity, since, value, [fix commands]). The order: critical first, then by the time it fired."""
    crit = sum(1 for r in rows if r[1] == "critical")
    warn = len(rows) - crit
    count = SEP.join(x for x in ([f"{n(crit)} critical"] if crit else []) + ([f"{n(warn)} {'warning' if warn == 1 else 'warnings'}"] if warn else []))
    body = W.table(FIRING_COLS, [[alert(nm), sev(sv), since, value, cmd(*fix)] for nm, sv, since, value, fix in rows],
                   size="mid", extra_cls="firing")
    return W.block("firing", f"Firing: {count}", body, aside=f'what ended, and the delivery: {a("#alerts", "alerts")}', source=ALERT_ROWS)


# ---------------------------------------------------------------- the parts
STALE_AT = "10:38:02"          # the last status row of collect in the fail state
DOWN_SINCE = "10:36:41"        # ClickHouse stops answering in the store-down state
DOWN_LAST = "10:36:40"         # the last tick that read ClickHouse
STALE_ROWS = W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True, when=W.at(f"2026-12-09 {STALE_AT}Z"))
FIRST_AT = "2026-12-09 10:41:30Z"
FIRST_ROWS = W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True, when=W.at(FIRST_AT))
FIRST_ALERTS = W.src(["PostgreSQL: alert_state"], json="/v1/status", pg=True, when=W.at(FIRST_AT))
NK = '<span class="words">—</span>'                  # first start: a count that is not known yet shows "—"
COLLECT_ROW = "status row of <code>collect</code>"


def rows_of(mode):
    return {"fail": STALE_ROWS, "first": FIRST_ROWS}.get(mode, ROWS)


def stale_say():
    """A block whose source row is stale shows the last values of that row with their time (web.md#status)."""
    return W.say(W.unknown(f"no sign of life since {t(STALE_AT)}") + ": these are the last values of the status row of "
                 "<code>collect</code>, not current ones.")


def part(bid, head, body, mode="ok", aside=None, h=None, stale=True, source=None):
    """One closed part, or with `h` one block of the part Collect. In the fail state a block of collect's row says so first."""
    pre = stale_say() if (mode == "fail" and stale) else ""
    source = source or rows_of(mode if stale else "ok" if mode == "fail" else mode)
    if h:
        return W.block(bid, head, pre + body, aside=aside, source=source, h=h)
    return W.closed(bid, head, pre + body + source, aside)


def unk(words=None):
    """Unknown: the dotted lens. Alone in a value cell it stays short; with words it is a line of words."""
    if words is None:
        return f'<span class="state unknown">{W.signs.state_sign("unknown")}<span class="words">unknown</span></span>'
    return W.unknown(words)


def chain_facts(mode="ok"):
    """The write chain: chain time per epoch, repeated bodies, the dedupe map, read pauses."""
    if mode == "first":
        return facts([("chain time", NK, "needs the first epoch"), ("repeated bodies", NK, None),
                      ("dedupe map", NK, "no event received yet"), ("read pauses", f"{n(0)} in the last {q(10, 'min')}", None)])
    chain = ((unk(f"no epoch acknowledged since {t('10:36:39')}"), "one epoch waits for it; reading paused")
             if mode == "down" else
             (f"{q('0.31', 's')} of the {q(2, 's')} epoch{SEP}{d('16')} %",
              "the credit halves above 50 %; <code>ChainSlow</code> above 50 % for 10 min"))
    return facts([
        ("chain time", chain[0], chain[1]),
        ("repeated bodies", q("0.02", "%"), "a richer body written over a stored one"),
        ("dedupe map", f"{q('99.6', '%')} of the events received of a known id resolved in RAM", "since collect started; target 99 %"),
        ("read pauses", f"{n(0)} in the last {q(10, 'min')}", None)])


def sockets_block(mode="ok"):
    if mode == "first":
        body = facts([("live sockets", n(41), f"of {n(50)} relays{SEP}{n(9)} connecting"),
                      ("history sockets", n(0), f"history starts when live is stable (about {q(1, 'min')})"),
                      ("new events", NK, "no event has arrived"),
                      ("ids waiting for a body", n(0), None), ("sessions open", n(41), "live"),
                      ("ended in the last hour", n(0), None),
                      ("oldest open window", NK, f"history queued for {n(50)} relays"), ("hot partitions", NK, "no partition yet")])
        return part("sockets", "Sockets and sessions", body, mode, aside=COLLECT_ROW, h=4)
    ended = SEP.join(f"<code>{s}</code> {n(v)}" for s, v in
                     [("ok", 1904), ("interrupted", 12 if mode != "down" else 12 + LIVE), ("saturated", 3), ("refused", 2), ("no_credit", 0)])
    down = mode == "down"
    body = facts([
        ("live sockets", n(LIVE), f"of {n(S.COLLECTED)} collected{SEP}{n(CONNECTING)} connecting{SEP}{n(BACKOFF)} in backoff" if not down
         else f"open, not read: reading paused at {t(DOWN_SINCE)}, live sessions ended <code>interrupted</code>"),
        ("history sockets", f"{n(212)}{SEP}NIP-77 {n(140)}{SEP}paged REQ {n(72)}", None),
        ("new events", f"{d('34.7')} per second" if not down else unk(),
         f"{d('336')} events received per second{SEP}{q(1, 'min')} average" if not down
         else f"last known {d('34.7')} per second at {t('10:36:39')}"),
        ("ids waiting for a body", n(12408), "announced by NIP-77"),
        ("sessions open", f"{n(LIVE + 212)}{SEP}live {n(LIVE)}{SEP}history {n(212)}" if not down
         else f"{n(212)}{SEP}live {n(0)}{SEP}history {n(212)}", None),
        ("ended in the last hour", ended, None),
        ("oldest open window", f"{W.day('2021-04')} <span class=\"unit\">month of the events</span>",
         f"{n(DONE)} of {n(S.COLLECTED)} relays have no window left"),
        ("hot partitions", "<code>sightings 202612</code>" + SEP + "<code>events 202612</code>" if not down
         else unk(), None if not down else f"last known at {t('10:36:39')}: <code>sightings 202612</code>, "
                                           "<code>events 202612</code>")])
    return part("sockets", "Sockets and sessions", body, mode, aside=COLLECT_ROW, h=4)


def lag_block(mode="ok"):
    cols = [W.C("Stage", "words"), W.C("Seconds", "num", r=True), W.C("What it is", "words", br=True)]
    rule = f"<code>LiveLagHigh</code> above {q(5, 's')} for {q(5, 'min')}"
    if mode == "first":
        rows = [[s, NK, w] for s, w in (("socket → admitted", "check and dedupe of each event received"),
                                        ("admitted → epoch closed", f"about the epoch: one write each {q(2, 's')}"),
                                        ("epoch → chain acknowledged", "the engine writes the epoch"),
                                        ("acknowledged → derived", "the read indexes have the rows"))]
        rows.append(["<b>receive → queryable, p95</b>", NK, rule])
        body = W.say("No epoch has closed yet: each stage shows “—” until the first one.") + W.table(cols, rows, size="mid", dense=True)
        return part("lag", "Lag per stage", body, mode, aside=COLLECT_ROW, h=4)
    if mode == "down":
        na = '<span class="na">–</span>'
        cols = cols + [W.C("Now", "words", k="now")]
        rows = [["socket → admitted", q("0.03", "s"), "check and dedupe of each event received", na],
                ["admitted → epoch closed", q("2.00", "s"), f"about the epoch: one write each {q(2, 's')}", na],
                ["epoch → chain acknowledged", unk(), "the engine wrote the epoch",
                 f"none since {t('10:36:39')}; one epoch waits; reading paused"],
                ["acknowledged → derived", unk(), "the read indexes have the rows", f"last at {t('10:36:39')}"],
                ["<b>receive → queryable, p95</b>", f"<b>{q(330, 's')}</b>", rule, "firing"]]
    else:
        rows = [["socket → admitted", q("0.03", "s"), "check and dedupe of each event received"],
                ["admitted → epoch closed", q("2.00", "s"), f"about the epoch: one write each {q(2, 's')}"],
                ["epoch → chain acknowledged", q("0.31", "s"), f"the engine wrote the epoch; {d('16')} % of the epoch"],
                ["acknowledged → derived", q("0.90", "s"), "the read indexes have the rows"],
                ["<b>receive → queryable, p95</b>", f"<b>{q('3.40', 's')}</b>", rule]]
    body = (W.table(cols, rows, size="mid", dense=True)
            + W.cap("When receive → queryable grows, the stage at fault is the one that grows."))
    return part("lag", "Lag per stage", body, mode, aside=COLLECT_ROW, h=4)


AGO = '<span class="words">ago</span>'      # a word in a number column keeps the text face
NO_POINT = '<span class="muted words">no point</span>'     # this input has no such point; "—" is a value not known yet
GOV_COLS = [W.C("Input", "words"), W.C("Now", "num"), W.C("Halves at", "num"), W.C("Zero at", "num")]


def governor_block(mode="ok"):
    above = '<span class="words">above</span> ' + n(0)
    if mode == "first":
        rows = [["parts in the busiest partition", NK, n(300), n(600)], ["merge pool use", NK, d("0.9"), NO_POINT],
                ["chain time per epoch", NK, q("50", "%"), NO_POINT],
                ["delayed inserts in the last tick", n(0), above, NO_POINT],
                ["ids waiting for a body", n(0), NO_POINT, NO_POINT],
                ["disk free", q("3.61", "TB"), NO_POINT, q("16.7", "GB")]]
        say = "History credit not computed yet: history has not started."
        cap = (f"“no point”: this input has none. The disk point is the history guard, from the floor of {q(10, 'GB')}: "
               "there is no partition yet.")
    elif mode == "down":
        u = unk()
        rows = [["parts in the busiest partition", u, n(300), n(600)],
                ["merge pool use", u, d("0.9"), NO_POINT],
                ["chain time per epoch", u, q("50", "%"), NO_POINT],
                ["delayed inserts in the last tick", u, above, NO_POINT],
                ["ids waiting for a body", n(12408), NO_POINT, NO_POINT],
                ["disk free", u, NO_POINT, q("51.7", "GB")]]
        say = (f"History credit {q('100', '%')}, last computed at {t(DOWN_LAST)}. The inputs read from ClickHouse are "
               f"unknown since {t(DOWN_SINCE)}.")
        cap = "“no point”: this input has none."
    else:
        rows = [["parts in the busiest partition", n(87), n(300), n(600)],
                ["merge pool use", d("0.31"), d("0.9"), NO_POINT],
                ["chain time per epoch", q("16", "%"), q("50", "%"), NO_POINT],
                ["delayed inserts in the last tick", n(0), above, NO_POINT],
                ["ids waiting for a body", n(12408), NO_POINT, NO_POINT],
                ["disk free", q("3.19", "TB"), NO_POINT, q("51.7", "GB")]]
        say = (f"History credit {q('100', '%')}, steady for {q(6, 'h')}. The credit is the only knob the system turns by "
               "itself; it never slows live collection.")
        cap = f'“no point”: this input has none. Why the credit has this value: {a("#history", "history")}.'
    cap += f" Above {n(5_000_000)} ids waiting for a body, new NIP-77 sessions wait; the credit does not change."
    tick = {"first": "10:41:30", "fail": STALE_AT}.get(mode, "10:42:10")
    body = W.say(say) + W.table(GOV_COLS, rows, form="plain", dense=True) + W.cap(cap)
    return (part("governor", "Governor", body, mode, aside=f"tick {t(tick)}{SEP}every {q(10, 's')}", h=4)
            + part("chain", "Write chain", chain_facts(mode), mode, aside=COLLECT_ROW, h=4))


MEM = [("clickhouse", "4.60", "5.32"), ("collect", "2.10", "2.40"), ("serve", "0.31", "0.60"), ("postgres", "0.20", "0.26"),
       ("census", "0.40", "1.07"), ("maintain", "0.22", "1.07"), ("tor", "0.09", "0.27")]
MEM_FIRST = [("clickhouse", "0.90", "3.01"), ("collect", "0.41", "1.36"), ("serve", "0.05", "0.34"),
             ("postgres", "0.08", "0.15"), ("census", "0.12", "1.07"), ("maintain", "0.08", "1.07")]


def memory_block(mode="ok"):
    rows = []
    for s, u, l in (MEM_FIRST if mode == "first" else MEM):
        if mode == "fail" and s == "collect":
            rows.append([f"<code>{s}</code>", unk(), q(l, "GB"), unk()])
        else:
            rows.append([f"<code>{s}</code>", q(u, "GB"), q(l, "GB"), q(f"{float(u) / float(l) * 100:.0f}", "%")])
    budget = (f"Budget {q(7, 'GB')} (<code>bigbrotr.toml</code>: the computed need {q('6.1', 'GB')}, rounded up to a whole GB)."
              if mode == "first" else f"Budget {q(11, 'GB')} (<code>resources.memory</code>).")
    body = (W.say(budget + " The reading is cgroup <code>memory.current</code>, not RSS.")
            + W.table([W.C("Service", "key"), W.C("Used", "num"), W.C("Limit", "num"), W.C("Of its limit", "num")], rows,
                      dense=True)
            + facts([("oom_kill", f"{n(0)} since start", None)]))
    # each service writes its own reading: only the row of collect is missing when collect is stale
    return part("memory", "Memory", body, mode, aside="status rows", h=4, stale=False)


def collect_part(mode="ok"):
    return W.closed("collect", "Collect", lag_block(mode) + governor_block(mode) + sockets_block(mode) + memory_block(mode),
                    "<code>bigbrotr status collect</code> prints the same")


END_HOST = "wss://relay.nostr.band"          # the host that sets the end of history: the longest queue of windows


def history_part(mode="ok"):
    """What holds the history credit, the history download rate, the host that sets the end (`status history`)."""
    if mode == "first":
        body = facts([("how far", f"{n(0)} of {n(50)} relays done, {n(0)} begun", f"history starts when live is stable (about {q(1, 'min')})"),
                      ("credit", NK, "not computed yet: history has not started"),
                      ("download", NK, "not started"), ("sets the end", NK, f"history queued for {n(50)} relays")])
    else:
        down = mode == "down"
        body = facts([
            ("how far", f"{n(DONE)} of {n(S.COLLECTED)} relays done, {n(BEGUN)} begun", "done: nothing is left to ask"),
            ("credit", f"{q('100', '%')}, steady for {q(6, 'h')}" if not down else f"{q('100', '%')}, last computed at {t(DOWN_LAST)}",
             f'no input holds it: each one is under its halving point ({a("#governor", "governor")})' if not down
             else "history is paused while ClickHouse does not answer"),
            ("download", q("1.2", "MB/s") if not down else q(0, "MB/s"),
             f"of {q(5, 'MB/s')} (<code>resources.bandwidth</code>){SEP}{q('41.2', 'GB')} in the last 24 h" if not down
             else f"paused since {t(DOWN_SINCE)}"),
            ("sets the end", W.relay(END_HOST), f'about {q(9, "days")} left, <span class="muted">est</span>: its host allows '
                                                f"one history request at a time, and {n(212)} windows wait"),
            ("history guard", f"history stops below {q('51.7', 'GB')} free", f"{q('3.19', 'TB')} free now" if not down
             else f"last known {q('3.19', 'TB')} free at {t(DOWN_LAST)}")])
    return part("history", "History", body, mode, aside="<code>bigbrotr status history</code> prints the same")


PAUSED_RELAY, REFUSING_RELAY = "wss://nostr.mom", "wss://relay.nostr.bg"
BACKOFF_ROWS = [("wss://nostr.oxtr.dev", "dns", "no A or AAAA record", "11:02Z"),
                ("wss://nostr.bongbong.com", "timeout", "no answer to the upgrade in 10 s", "10:51Z"),
                ("wss://relay.example.net", "port-closed", "connection refused", "10:44Z")]


def relays_part(mode="ok"):
    """The relays with no live socket (`status relays`): waiting (rate limit) and refusing, by the daily revisit only,
    and in backoff, each with its reason. A relay links to its page; a count leads to its relays in the list."""
    def more(socket, total, shown=1):
        return a(f"/relays?view=collection&socket={socket}", f"{n(total - shown)} more") if total > shown else ""
    if mode == "first":
        body = facts([("waiting (rate limit)", n(0), None), ("refuse this installation", n(0), None),
                      ("daily revisit only", n(0), None),
                      ("in backoff", n(0), f"{n(9)} relays are connecting for the first time: no backoff yet")])
        return part("relays", "Relays", body, mode, aside="<code>bigbrotr status relays</code> prints the same")
    p, r = S.ROW[PAUSED_RELAY], S.ROW[REFUSING_RELAY]
    body = (facts([
        ("waiting (rate limit)", n(S.PAUSED),
         f'{W.relay(PAUSED_RELAY)} until {d(p["paused_until"])} ({W.esc(p["refusal"])}){SEP}{more("paused", S.PAUSED)}'),
        ("refuse this installation", n(S.REFUSING),
         f'{W.relay(REFUSING_RELAY)} since {W.day(r["refuses_since"])} ({W.esc(r["refusal"])}){SEP}{more("refused", S.REFUSING)}'),
        ("daily revisit only", n(0), "relays beyond the live budget or the per-address cap"),
        ("in backoff", n(BACKOFF), "the connection failed; the next try waits longer each time")])
        + W.table([W.C("Relay in backoff", "key"), W.C("Reason", "val", r=True), W.C("What it means", "words", k="means"),
                   W.C("Next try", "time", k="next try")],
                  [[W.relay(u), f"<code>{rs}</code>", words, d(nxt)] for u, rs, words, nxt in BACKOFF_ROWS], size="mid", dense=True)
        + W.more(f'{more("backoff", BACKOFF, len(BACKOFF_ROWS))} in backoff, each with its reason.'))
    return part("relays", "Relays", body, mode, aside="<code>bigbrotr status relays</code> prints the same")


def census_part(mode="ok"):
    if mode == "first":
        body = facts([("round", f"{n(1)} running", f"started {t('10:41:04')}; <code>open</code> and <code>read</code> every {q(30, 'min')} per relay"),
                      ("relays checked", f"{n(0)} of {n(50)}", "the seed list"),
                      ("health", f"{W.lens('relay_health', 'unknown')} {n(50)}", "no round has ended"),
                      ("candidates waiting", n(0), "validated as they arrive"),
                      ("canary", NK, "the first probe runs with the first round"), ("NIP-66 publication", "<code>off</code>", None)])
        return part("census", "Census", body, mode, aside="<code>bigbrotr status census</code> prints the same", stale=False)
    h = SEP.join(f"{a('/relays?health=' + w, W.lens('relay_health', w))} {n(S.HEALTH[w])}" for w in ("up", "down")) \
        + f"{SEP}{W.lens('relay_health', 'unknown')} {n(S.HEALTH_UNKNOWN)}"
    rnd = ((f"{d('1757')} at {t('10:35:02')}", f"round {d('1758')} waits: its rows cannot be written while ClickHouse does not answer") if mode == "down" else
           (f"{d('1758')} at {t('10:40:02')}", f"a round every {q(5, 'min')}; <code>open</code> and <code>read</code> "
            f"every {q(30, 'min')} per relay"))
    body = facts([
        ("round", rnd[0], rnd[1]),
        ("relays checked", f"{n(S.COLLECTED)} active on {n(S.ADDRESSES)} addresses and {n(S.ADDRESSES_CDN)} CDN addresses", None),
        ("health", h, f"{n(S.REFUSING)} of them refuse this installation: their health stays as it was"),
        ("candidates waiting", n(S.CANDIDATES), "validated as they arrive"),
        ("canary", f"last probe {n(3)} of {n(3)} answered, DNS ok", f"pool of {n(9)}{SEP}a round counts at {n(2)} of {n(3)}"),
        ("NIP-66 publication", "<code>off</code>", None)])
    return part("census", "Census", body, mode, aside="<code>bigbrotr status census</code> prints the same", stale=False)


GUARD_COLS = [W.C("Guard", "key"), W.C("Stops below, free", "num", r=True), W.C("What stops", "words", br=True)]
GUARDS = [["the history guard", q("51.7", "GB"), "history, audit, imports, rebuilds, compaction, the ranking, the monthly statistics"],
          ["the collection guard", q("41.3", "GB"), "every live subscription, the daily statistics; no epoch is lost"],
          ["engine refusal", q("31.0", "GB"), "ClickHouse refuses inserts; <code>InsertRejected</code> fires"]]


def fmt_unit(u):
    return f'<span class="unit">&nbsp;{u}</span>'


def disk_part(mode="ok"):
    guards = GUARDS
    if mode == "first":
        line = (f'<p class="disk-line"><span class="fig-num d">3.61</span>{fmt_unit("TB")} <span class="muted">free on '
                f'<code>./data</code></span></p>'
                + facts([("used", q("0.2", "GB"), None), ("growth", NK, f"needs {q(7, 'days')} of data"),
                         ("days to the history guard", NK, "needs the growth")]))
        guards = [[g[0], q(v, "GB"), g[2]] for g, v in zip(GUARDS, ("16.7", "13.3", "10.0"))]
        cap = f"No partition yet: the guards come from the floor of {q(10, 'GB')} (<code>disk_free_min = \"auto\"</code>)."
    elif mode == "down":
        line = (f'<p class="disk-line">{unk()} <span class="muted">ClickHouse does not answer since {t(DOWN_SINCE)}</span></p>'
                + facts([("free", unk(), f"last known {q('3.19', 'TB')} at {t(DOWN_LAST)}"),
                         ("used", unk(), f"last known {q(412, 'GB')} at {t(DOWN_LAST)}"),
                         ("growth", unk(), f"last known {q('+1.4', 'GB/day')} at {t(DOWN_LAST)}"),
                         ("days to the history guard", unk(), f"last known about {q('2,241', 'days')} at {t(DOWN_LAST)}")]))
        cap = f"The guards as last computed at {t(DOWN_LAST)}, from the partition sizes in ClickHouse."
    else:
        line = (f'<p class="disk-line"><span class="fig-num d">3.19</span>{fmt_unit("TB")} <span class="muted">free on '
                f'<code>./data</code></span></p>'
                + facts([("used", q(412, "GB"), "by ClickHouse"),
                         ("growth", f"{q('+1.4', 'GB/day')}", "mean of the last 7 days"),
                         ("days to the history guard", f'about {q("2,241", "days")}, 6 years <span class="muted">est</span>',
                          "at the growth of the last 7 days")]))
        cap = f"From <code>disk_free_min</code> = {q(31, 'GB')}, computed: {d('1.2')} × the largest partition."
    body = line + W.table(GUARD_COLS, guards, size="mid", dense=True) + W.cap(cap)
    return part("disk", "Disk", body, mode, aside="<code>bigbrotr status disk</code> prints the same")


def backup_part(mode="ok"):
    if mode == "first":
        body = facts([("target", "<code>none</code>", "a setup gap: <code>BIGBROTR_BACKUP_URL</code> is not set"),
                      ("last backup", NK, "no backup"), ("verify", NK, "no backup")])
    elif mode == "fail":
        body = facts([
            ("target", "<code>s3</code>", None),
            ("last backup", f"ok {W.at('2026-12-08 03:00:14Z')}, {q(31, 'h')} ago {BANG}",
             f"the run of {t('03:00:00')} failed: <code>s3: 403 Forbidden</code>"),
            ("next", W.at("2026-12-10 03:00Z"), None),
            ("verify", f"{n(41)} of {n(112)} partitions this cycle", "last failure none")])
    else:
        body = facts([
            ("target", "<code>s3</code>", None),
            ("last backup", f"ok {t('03:00:14')}, {q(7, 'h')} {q(42, 'min')} ago", f"increment {q('17.6', 'GB')}"),
            ("next", W.at("2026-12-10 03:00Z"), "waits until ClickHouse answers" if mode == "down" else None),
            ("verify", f"{n(41)} of {n(112)} partitions this cycle", "last failure none")])
    return part("backup", "Backup", body, mode, aside="<code>bigbrotr status backup</code> prints the same", stale=False)


def maintain_part(mode="ok"):
    if mode == "first":
        body = facts([("scrub", NK, "no partition yet"), ("derived rebuilds", f"{n(0)} insert days marked", None),
                      ("statistics", "no complete insert day yet", f"the first closes at {W.at('2026-12-10 00:30Z')}"),
                      ("clock offset", q(0, "s"), "<code>ClockOffset</code> above 60 s")])
    else:
        body = facts([
            ("scrub", f"day {n(22)} of {n(30)}{SEP}{n(0)} rows with a wrong id or signature", None),
            ("derived rebuilds", f"{n(0)} insert days marked", None),
            ("statistics", f"complete to {W.day(S.COMPLETE_TO)}", f"the day closes at {d('00:30Z')}"),
            ("clock offset", q(0, "s"), "<code>ClockOffset</code> above 60 s")])
    return part("maintain", "Maintain", body, mode, aside=f"<code>maintain</code> {W.lens('role_state', 'idle')}", stale=False)


ROLE_COLS = [W.C("Role", "key"), W.C("State", "state", r=True), W.C("Since", "time"), W.C("Last sign of life", "num"),
             W.C("Now", "words", br=True)]
S_LISTEN = S.LISTEN


def role_rows(mode="ok"):
    if mode == "first":
        return [
            ["<code>collect</code>", W.lens("role_state", "running"), W.at("2026-12-09 10:41:04Z"), f"{q(3, 's')} {AGO}",
             f"{n(41)} of {n(50)} relays connected"],
            ["<code>census</code>", W.lens("role_state", "running"), W.at("2026-12-09 10:41:04Z"), f"{q(6, 's')} {AGO}",
             "first round running"],
            ["<code>serve</code>", W.lens("role_state", "running"), W.at("2026-12-09 10:41:05Z"), f"{q(0, 's')} {AGO}",
             f"<code>{W.esc(S_LISTEN)}</code>{SEP}<code>private</code>"],
            ["<code>maintain</code>", W.lens("role_state", "idle"), W.at("2026-12-09 10:41:04Z"), f"{q(8, 's')} {AGO}",
             f"next: <code>statistics</code> at {W.at('2026-12-10 00:30Z')}"]]
    if mode == "fail":
        collect = ["<code>collect</code>", W.lens("role_state", "stale"), W.at("2026-12-03 07:12:40Z"),
                   f"{q(4, 'min')} {q(8, 's')} {AGO}", f"no sign of life since {t(STALE_AT)}"]
    elif mode == "down":
        collect = ["<code>collect</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:40Z"), f"{q(4, 's')} {AGO}",
                   f"waits for ClickHouse and goes on by itself{SEP}reading paused{SEP}live sessions ended <code>interrupted</code>"]
    else:
        collect = ["<code>collect</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:40Z"), f"{q(4, 's')} {AGO}",
                   f"{n(LIVE)} relays live{SEP}{d('34.7')} new events per second"]
    census = (f"round {d('1757')} done at {t('10:35:02')}; round {d('1758')} waits for ClickHouse" if mode == "down"
              else f"round {d('1758')} done at {t('10:40:02')}")
    serve = (f"record pages answer <code>503 store-unavailable</code>{SEP}<code>/status</code> answers" if mode == "down"
             else f"<code>{W.esc(S_LISTEN)}</code>{SEP}<code>private</code>{SEP}{n(41)} requests per minute")
    maintain = ("jobs wait until ClickHouse answers" if mode == "down"
                else f"next: <code>backup</code> at {W.at('2026-12-10 03:00Z')}")
    return [collect,
            ["<code>census</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:40Z"), f"{q(7, 's')} {AGO}", census],
            ["<code>serve</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:41Z"), f"{q(0, 's')} {AGO}", serve],
            ["<code>maintain</code>", W.lens("role_state", "idle"), W.at("2026-12-03 07:12:40Z"), f"{q(9, 's')} {AGO}", maintain]]


def roles_part(mode="ok"):
    body = (W.table(ROLE_COLS, role_rows(mode), size="mid")
            + W.cap(f"A role whose status row is older than 3 ticks ({q(30, 's')}) is <code>stale</code>: the verdict is "
                    "<code>fail</code>."))
    return W.closed("roles", "Roles", body + (FIRST_ROWS if mode == "first" else ROWS))


ALERT_COLS = [W.C("Alert", "key"), W.C("Severity", "val", r=True), W.C("Since", "time"), W.C("Rule", "words", br=True),
              W.C("Value", "words")]
RESOLVED_COLS = [W.C("Alert", "key"), W.C("Severity", "val", r=True), W.C("From", "time"), W.C("To", "time"),
                 W.C("Rule", "words", br=True), W.C("Value", "words", br=True)]
RULE = {
    "LiveLagHigh": f"live lag p95 above {q(5, 's')} for {q(5, 'min')}",
    "RoleDown": f"a role's status row older than 3 ticks ({q(30, 's')}), or more than {n(3)} restarts in {q(10, 'min')}",
    "BackupLate": f"a backup target is set and the last good backup is more than {q(26, 'h')} old",
}


def alerts_part(firing=(), resolved=None, notify=None, source=None, early=None):
    """The alerts in full: the rule and the value of each alert that fires, the warnings that wake nobody, the alerts
    that ended in the last 24 h, and where the alerts go. firing: (name, severity, since, value, fix)."""
    parts = [f'<h4 class="minor">Firing: <span class="d">{len(firing)}</span></h4>']
    parts.append(W.table(ALERT_COLS, [[alert(nm), sev(sv), since, RULE[nm], value] for nm, sv, since, value, _ in firing],
                         size="wide", extra_cls="alerts") if firing else W.say("No alert is firing."))
    # when the early signs cannot be evaluated, their count is unknown, never 0
    wn = f'{unk()} for <span class="d">2</span>' if early else '<span class="d">0</span>'
    parts.append(f'<h4 class="minor">Warnings, which wake nobody: {wn}</h4>')
    parts.append(W.say((early or "Neither <code>PartsHigh</code> nor <code>ChainSlow</code> is firing.") + " They are early signs, apart from "
                       "the alerts above: they come about half an hour before <code>LiveLagHigh</code>."))
    res = resolved if resolved is not None else [
        [alert("LiveLagHigh"), sev("warn"), W.at("2026-12-09 03:30:20Z"), W.at("2026-12-09 03:36:02Z"),
         RULE["LiveLagHigh"], f"live p95 {q('6.2', 's')}"]]
    parts.append(f'<h4 class="minor">Ended in the last {q(24, "h")}: <span class="d">{len(res)}</span></h4>')
    parts.append(W.table(RESOLVED_COLS, res, size="wide", extra_cls="alerts") if res else W.say("None."))
    parts.append(facts([
        ("notify", notify or f"<code>on</code>{SEP}last alert sent {t('03:36:02')} {W.mark('ok', 'delivered')}", "never the URL"),
        ("heartbeat", "<code>off</code>", "a setup gap, not a warning")], cls="setup"))
    return W.closed("alerts", "Alerts", "".join(parts) + (source or ALERT_ROWS))


def parts(mode, *last, first=""):
    """Every number of now, in closed parts in the order of `bigbrotr status <part>`; then the roles and the alerts."""
    inner = "".join([first, collect_part(mode), history_part(mode), relays_part(mode), census_part(mode), disk_part(mode),
                     backup_part(mode), maintain_part(mode), *last])
    return f'<section class="group" id="parts" aria-labelledby="h-parts"><h2 id="h-parts">Every part</h2><div class="parts">{inner}</div></section>'


def normal_body(paused=False):
    return (title(paused=paused) + verdict_line("ok") + movement()
            + parts("ok", roles_part(), alerts_part(), first=summary(ok_rows())))


# ---------------------------------------------------------------- ClickHouse down
def store_down_body():
    since = t(DOWN_SINCE)
    note = W.notice("warn", f"ClickHouse does not answer since {since} ({q(5, 'min')} {q(29, 's')})",
                    "This page reads PostgreSQL, so the roles and the alerts are current. A number that is read from "
                    "ClickHouse shows its last known value with its time. <code>collect</code> waits: the epoch that is not "
                    "acknowledged holds its permits, reading is paused and the live sessions end <code>interrupted</code>. "
                    "When the engine answers, each relay asks its gap again as <code>req</code>. Lost: the live arrival "
                    "times of the gap.",
                    ways=["docker compose ps clickhouse", "docker compose logs clickhouse --tail 50", "bigbrotr doctor"],
                    sr="Warning")
    firing = [("LiveLagHigh", "warn", W.at("2026-12-09 10:41:41Z"), f"live {q(330, 's')} behind (p95)", ["bigbrotr status collect"])]
    notify = f"<code>on</code>{SEP}last alert sent {t('10:41:41')} {W.mark('ok', 'delivered')}"
    rows = [
        SETUP,
        ("collect", W.lens("role_state", "running"), [
            f"waits for ClickHouse{SEP}reading paused since {since} {BANG}",
            f"{n(LIVE)} sockets open, not read{SEP}live sessions ended <code>interrupted</code>",
            f"live {q(330, 's')} behind (p95) {BANG}"]),
        ("census", W.lens("role_state", "running"), [f"last check {q(7, 'min')} ago{SEP}round {d('1758')} waits for ClickHouse", HEALTH_LINE]),
        ("maintain", W.lens("role_state", "idle"), ["jobs wait until ClickHouse answers"]),
        ("seen", None, seen_lines(1_284_090_118, 9_412_501_402, 1_325_602, f"none since {d('10:36Z')} {BANG}")),
        ("history", None, [f"paused since {since} {BANG}", f"{n(DONE)} of {n(S.COLLECTED)} relays done, {n(BEGUN)} begun"]),
        ("disk", None, [unk(f"unknown{SEP}last known {q('3.19', 'TB')} free at {t(DOWN_LAST)}")]),
        ("backup", None, [BACKUP_OK]),
        ("notify", None, [notify + f"{SEP}heartbeat <code>off</code>"]),
    ]
    return (title() + verdict_line("warn", "LiveLagHigh", f"live {q(330, 's')} behind (p95), target {q(5, 's')}: the engine does not write",
                                   ["bigbrotr status collect"])
            + firing_block(firing) + note + movement()
            + parts("down", roles_part("down"),
                    alerts_part(firing, notify=notify,
                                early=f"<code>PartsHigh</code>, <code>ChainSlow</code>: {unk()}, ClickHouse does not answer since {since}."),
                    first=summary(rows)))


# ---------------------------------------------------------------- fail: a stale role and a critical alert
def fail_body():
    gone = f"no sign of life since {t(STALE_AT)}"
    firing = [
        ("RoleDown", "critical", W.at("2026-12-09 10:38:32Z"),
         f"<code>collect</code>: status row <span class='nowrap'>{q(4, 'min')} {q(8, 's')}</span> old",
         ["docker compose ps", "docker compose logs collect"]),
        ("BackupLate", "warn", W.at("2026-12-09 05:00:14Z"), f"last backup {q(31, 'h')} ago", ["bigbrotr backup run"])]
    notify = f"<code>on</code>{SEP}last alert sent {t('10:38:32')} {W.mark('ok', 'delivered')}"
    rows = [
        SETUP,
        ("collect", W.lens("role_state", "stale"), [
            f"{gone} {CROSS}",
            f"its last row: {n(LIVE)} of {n(S.COLLECTED)} relays live{SEP}{d('34.7')} events/s new"]),
        ("census", W.lens("role_state", "running"), [f"last check {q(2, 'min')} ago", HEALTH_LINE]),
        ("maintain", W.lens("role_state", "idle"), [f"next: backup in {q(16, 'h')} {q(18, 'min')}{SEP}the run of {t('03:00:00')} failed"]),
        ("seen", None, seen_lines(1_284_101_902, 9_412_640_118, 1_328_690, f"as of the last row of <code>collect</code>, {t(STALE_AT)} {BANG}")),
        ("history", None, [f"{gone} {BANG}", f"its last row: {n(DONE)} of {n(S.COLLECTED)} relays done, {n(BEGUN)} begun"]),
        ("disk", None, [f"{q(412, 'GB')} used{SEP}{q('3.19', 'TB')} free on <code>./data</code>{SEP}measured at {t(STALE_AT)}"]),
        ("backup", None, [f"<code>s3</code>{SEP}last ok {q(31, 'h')} ago {BANG}"]),
        ("notify", None, [notify + f"{SEP}heartbeat <code>off</code>"]),
    ]
    return (title("2026-12-09 10:42:10Z")
            + verdict_line("fail", "RoleDown", f"<code>collect</code>: {gone}", ["docker compose ps", "docker compose logs collect"])
            + firing_block(firing) + movement()
            + parts("fail", roles_part("fail"),
                    alerts_part(firing, notify=notify,
                                early=f"<code>PartsHigh</code>, <code>ChainSlow</code>: {unk()}, no sign of life of <code>collect</code> since {t(STALE_AT)}."),
                    first=summary(rows, tail=W.cap("Nothing was deleted. No acknowledged epoch was lost."))))


# ---------------------------------------------------------------- first start
def first_body():
    """In the first minutes the summary is a list of checks, not a dashboard of zeros; every part is there, and a
    value that is not known yet shows "—" with the reason (web.md#status, #states)."""
    return (title(FIRST_AT) + first_start_block() + movement("first")
            + parts("first", roles_part("first"), alerts_part(resolved=[], notify="<code>off</code>", source=FIRST_ALERTS)))


FIRST_OFF = {"Events": "no event is stored yet", "Coverage": "no history session has ended yet", "Statistics": "the first complete insert day is 2026-12-09"}


def pages():
    common = dict(place="Status", json=["/v1/status", "/v1/status/hours?last=day"], cli="bigbrotr status")
    return [
        W.Page("status.html", "/status", "Status", normal_body(), script=True, share_title="ok · Status", state="a healthy installation, one setup gap", **common),
        W.Page("status-paused.html", "/status?refresh=off", "Status", normal_body(paused=True),
               share_title="ok · Status", state="the refresh is paused: the page loads no script", **common),
        W.Page("status-first-start.html", "/status", "Status", first_body(), script=True, as_of_words="no data yet",
               share_title="ok · Status", disabled=FIRST_OFF, state="the first minutes of a new installation", **common),
        W.Page("status-store-down.html", "/status", "Status", store_down_body(), script=True, verdict="warn",
               verdict_reason="LiveLagHigh", share_title="warn · LiveLagHigh · Status",
               as_of_words=f"last data as of {W.at('2026-12-09 10:36:39Z')}{SEP}ClickHouse does not answer",
               state="ClickHouse does not answer: the page reads PostgreSQL", **common),
        W.Page("status-fail.html", "/status", "Status", fail_body(), script=True, verdict="fail", verdict_reason="RoleDown",
               share_title="fail · RoleDown · Status", as_of=W.at("2026-12-09 10:38:04Z"),
               state="a stale role and a critical alert: the alerts that fire stand under the verdict", **common),
    ]
