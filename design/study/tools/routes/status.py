"""Status (`/status`, operator): the verdict, the numbers that matter, the stages, the roles, the alerts
(web.md#status). It reads PostgreSQL, so it answers when ClickHouse is down.

Files: status.html, status-first-start.html, status-store-down.html, status-fail.html.
"""
import web as W
from web import SEP, d, n, q


def facts(rows, cls=""):
    """Facts whose values are words with values in them: the words in the text face, each value in mono (W.d, W.q)."""
    return W.facts([(r[0], r[1], r[2] if len(r) > 2 else None, True) for r in rows], cls=cls)


def first_start_block(on_home=False):
    """The first-start list: the summary of the status page in the first minutes, the same text as
    `bigbrotr status` (web.md#status). The home shows it to a token holder in place of the overview."""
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
    lead = "" if on_home else f'<p class="verdict-big">{W.lens("verdict", "ok")}</p>'     # the status page leads with its verdict
    body = (lead + W.lede("No events stored yet. Live subscriptions are open; the first events usually arrive within seconds "
                   f"and become queryable about {d(2)} to {q(4, 's')} after they arrive (one write epoch plus indexing).")
            + W.marks(items)
            + facts([("What you asked for", f"relays <code>discovered</code>{SEP}store <code>full</code>{SEP}encrypted "
                        f"<code>lean</code>{SEP}<span class=\"nowrap\">since <code>all</code></span>{SEP}memory <code>computed</code>", None, True)])
            + '<p class="ways">From a terminal:<code>bigbrotr status --watch</code><code>bigbrotr relay list</code>'
              '<code>bigbrotr config check</code></p>'
            + W.cap("No fake zeros: a count that is not known yet shows “—”."))
    head = "Welcome. Collection has started."             # web.md#first-start: the same words on the home and on status
    return W.block("first-start", head, body, aside=f"started {q(26, 's')} ago{SEP}refreshes every {q(10, 's')}",
                   source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True,
                                when=W.at("2026-12-09 10:41:30Z")))


def _half():
    return W.signs.use("lens-half", "lens") + '<span class="sr">in progress</span>'


def _ring():
    return W.signs.use("lens-ring", "lens") + '<span class="sr">not set up</span>'


# ---------------------------------------------------------------- the status document of this moment
# bigbrotr.status/1 as of 2026-12-09 10:42:10Z: the numbers of cli.md#status, on the installation of sample.py
NOW = "2026-12-09 10:42:10Z"
ROWS = W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True, when=W.at(NOW))
ALERT_ROWS = W.src(["PostgreSQL: alert_state"], json="/v1/status", pg=True, when=W.at(NOW))
DOC = "https://bigbrotr.com/docs/0.6/alerts"


def t(s):
    """A time of today, UTC, in the form of web.md#conventions."""
    return d(s + "Z")


def sev(severity):
    """The severity of an alert: a mark and its word; the word stays in ink."""
    return W.mark("err" if severity == "critical" else "warn") + f"<code>{severity}</code>"


def doc(name, anchor):
    return f'<a class="nowrap" href="{DOC}#{anchor}">{name}</a>'


def title(sub=None):
    return W.title("Status", json="/v1/status", sub=sub or [
        f"read from PostgreSQL: each role writes a status row every {q(10, 's')}",
        "the same document as <code>bigbrotr status</code>",
        f"refreshes every {q(10, 's')}"])


def verdict_line(state, reason=None, why=None, fix=None):
    """The ten-second answer: the verdict, its first reason and that reason's fix (api.md#res-status)."""
    r = f' <code class="reason">{reason}</code>' if reason else ""
    out = f'<p class="verdict-big">{W.lens("verdict", state)}{r}</p>'
    if why:
        out += f'<p class="verdict-why">{why}</p>'
    if fix:
        out += '<p class="ways">Ways forward:' + "".join(f"<code>{W.esc(f)}</code>" for f in fix) + "</p>"
    return out


def setup_line(gaps):
    """The setup line: only the gaps; it never sets the verdict (flow.md#alerts)."""
    words = SEP.join(f"{k} <code>{v}</code>" for k, v in gaps)
    return facts([("setup", words, "a gap is not an alert: it never sets the verdict. "
                     "Fix: write the secret file <code>heartbeat_url</code> "
                     "(<a href=\"https://bigbrotr.com/docs/0.6/monitoring\">monitoring</a>), then "
                     "<code>docker compose up -d</code>", True)], cls="setup")


def summary(state="ok", reason=None, why=None, fix=None, figs=None, gaps=(("heartbeat", "off"),), extra="",
            roles=None, alerts=None):
    figs = figs or [
        ("Relays live", n(1341), f"of {n(1482)} collected; {n(4)} connecting"),
        ("New events per second", d("34.7"), f"{d('336')} copies per second{SEP}{q(1, 'min')} average"),
        ("Receive → queryable, p95", q("3.4", "s"), f"<code>LiveLagHigh</code> above {q(5, 's')} for {q(5, 'min')}"),
        ("Stored", W.big(1_284_118_402), f"events{SEP}{W.big(9_412_770_118)} sightings{SEP}counted each minute"),
    ]
    body = (verdict_line(state, reason, why, fix)
            + W.figs(figs, "Status in short")
            + facts([("roles", (roles or f"{n(4)} of {n(4)} running") + f"{SEP}<a href=\"#roles\">roles</a>"),
                     ("alerts", (alerts or "none firing") + f"{SEP}<a href=\"#alerts\">alerts</a>")])
            + (setup_line(gaps) if gaps else "") + extra)
    return W.block("summary", "Summary", body, aside=f"as of {W.at(NOW)}", source=ROWS)


STALE_AT = "10:38:02"          # the last status row of collect in the fail state
DOWN_SINCE = "10:36:41"        # ClickHouse stops answering in the store-down state
DOWN_LAST = "10:36:40"         # the last tick that read ClickHouse


def stale_block(bid, head, span=6):
    """A block of collect's status row when collect is stale: the words of web.md#states, never the last values
    as if they were current."""
    body = W.say(W.unknown(f"no sign of life since {t(STALE_AT)}"))
    return W.block(bid, head, body, aside="status row of <code>collect</code>", source=ROWS, span=span)


def unk(words=None):
    """Unknown: the dotted lens. Alone in a value cell it stays short; with words it is a line of words."""
    if words is None:
        return f'<span class="state unknown">{W.signs.state_sign("unknown")}<span class="words">unknown</span></span>'
    return W.unknown(words)


def lag_block(mode="ok"):
    if mode == "fail":
        return stale_block("lag", "Lag per stage")
    if mode == "down":
        na = '<span class="na">–</span>'
        rows = [["socket → admitted", q("0.03", "s"), "check and dedupe of each copy", na],
                ["admitted → epoch closed", q("2.00", "s"), f"about the epoch: one write each {q(2, 's')}", na],
                ["epoch → chain acknowledged", unk(), "the engine wrote the epoch",
                 f"none since {t('10:36:39')}; one epoch waits; reading paused"],
                ["acknowledged → derived", unk(), "the read indexes have the rows", f"last at {t('10:36:39')}"],
                ["<b>receive → queryable, p95</b>", f"<b>{q(330, 's')}</b>",
                 f"<code>LiveLagHigh</code> above {q(5, 's')} for {q(5, 'min')}", "firing"]]
    else:
        rows = [["socket → admitted", q("0.03", "s"), "check and dedupe of each copy"],
                ["admitted → epoch closed", q("2.00", "s"), f"about the epoch: one write each {q(2, 's')}"],
                ["epoch → chain acknowledged", q("0.31", "s"), f"the engine wrote the epoch; {d('16')} % of the epoch"],
                ["acknowledged → derived", q("0.90", "s"), "the read indexes have the rows"],
                ["<b>receive → queryable, p95</b>", f"<b>{q("3.40", "s")}</b>",
                 f"<code>LiveLagHigh</code> above {q(5, 's')} for {q(5, 'min')}"]]
    cols = [W.C("Stage", "words"), W.C("Seconds", "num", r=True), W.C("What it is", "words", br=True)]
    if mode == "down":
        cols.append(W.C("Now", "words", k="now"))
    body = (W.table(cols, rows, size="mid", dense=True)
            + W.cap("When receive → queryable grows, the stage at fault is the one that grows."))
    return W.block("lag", "Lag per stage", body, aside="status row of <code>collect</code>", source=ROWS, span=6)


def chain_block(mode="ok"):
    if mode == "fail":
        return stale_block("chain", "Chain")
    chain = ((unk(f"no epoch acknowledged since {t('10:36:39')}"), "one epoch waits for it; reading paused")
             if mode == "down" else
             (f"{q('0.31', 's')} of the {q(2, 's')} epoch{SEP}{d('16')} %",
              "the credit halves above 50 %; <code>ChainSlow</code> above 50 % for 10 min"))
    body = facts([
        ("chain time", chain[0], chain[1]),
        ("repeated bodies", q("0.02", "%"), "bodies already written that the dedupe map did not know; "
         "<code>RepeatedBodies</code> above 1 %"),
        ("dedupe map", f"{q('99.6', '%')} of copies resolved in RAM", "since collect started; target 99 %"),
        ("read pauses", f"{n(0)} in the last {q(10, 'min')}", None)])
    return W.block("chain", "Chain", body, aside="status row of <code>collect</code>", source=ROWS, span=6)


def collect_block(mode="ok"):
    if mode == "fail":
        return stale_block("collect", "Collect")
    ended = SEP.join(f"<code>{s}</code> {n(v)}" for s, v in
                     [("ok", 1904), ("interrupted", 12 if mode == "ok" else 12 + 1341), ("saturated", 3), ("refused", 2), ("budget", 0)])
    live_note = (f"{n(4)} connecting{SEP}{n(125)} in backoff" if mode == "ok"
                 else f"open, not read: reading paused at {t('10:36:41')}, live sessions ended <code>interrupted</code>"
                      f"{SEP}{n(4)} connecting{SEP}{n(125)} in backoff")
    body = facts([
        ("live sockets", n(1341), live_note),
        ("history sockets", f"{n(212)}{SEP}NIP-77 {n(140)}{SEP}paged REQ {n(72)}", None),
        ("paused (rate limit)", n(9), "a refusal run shorter than 7 days; health does not change"),
        ("refuse this installation", n(3), "a refusal run of 7 days or more"),
        ("daily revisit only", n(0), "relays beyond the live budget or the per-address cap"),
        ("history download", q("1.2", "MB/s") if mode == "ok" else q(0, "MB/s"),
         f"of {q(5, 'MB/s')} (<code>resources.bandwidth</code>)" if mode == "ok" else f"paused since {t('10:36:41')}"),
        ("ids waiting for a body", n(12408), "announced by NIP-77"),
        ("sessions open", f"{n(1553)}{SEP}live {n(1341)}{SEP}history {n(212)}" if mode == "ok"
         else f"{n(212)}{SEP}live {n(0)}{SEP}history {n(212)}", None),
        ("ended in the last hour", ended, None),
        ("oldest open window", f"{W.day('2021-04')} <span class=\"unit\"><code>created_at</code> month</span>",
         f"{n(1211)} of {n(1482)} relays have no window left"),
        ("hot partitions", "<code>sightings 202612</code>" + SEP + "<code>events 202612</code>" if mode == "ok"
         else unk(), None if mode == "ok" else f"last known at {t('10:36:39')}: <code>sightings 202612</code>, "
                                                               "<code>events 202612</code>")])
    body += '<p class="cli">Each relay: <code>bigbrotr status --why relays</code></p>'
    return W.block("collect", "Collect", body, aside="status row of <code>collect</code>", source=ROWS, span=6)


AGO = '<span class="words">ago</span>'      # a word in a number column keeps the text face
NO_POINT = '<span class="muted words">no point</span>'     # this input has no such point; "—" is a value not known yet
GOV_COLS = [W.C("Input", "words"), W.C("Now", "num"), W.C("Halves at", "num"), W.C("Zero at", "num")]


def governor_block(mode="ok"):
    if mode == "fail":
        return stale_block("governor", "Governor")
    if mode == "down":
        u = unk()
        rows = [["parts in the busiest partition", u, n(300), n(600)],
                ["merge pool use", u, d("0.9"), NO_POINT],
                ["chain time per epoch", u, q("50", "%"), NO_POINT],
                ["delayed inserts in the last tick", u, '<span class="words">above</span> ' + n(0), NO_POINT],
                ["ids waiting for a body", n(12408), W.big(5_000_000), NO_POINT],
                ["disk free", u, NO_POINT, q("51.7", "GB")]]
        say = (f"History credit {q('100', '%')}, last computed at {t(DOWN_LAST)}. The inputs read from ClickHouse are "
               f"unknown since {t(DOWN_SINCE)}.")
    else:
        rows = [["parts in the busiest partition", n(87), n(300), n(600)],
                ["merge pool use", d("0.31"), d("0.9"), NO_POINT],
                ["chain time per epoch", q("16", "%"), q("50", "%"), NO_POINT],
                ["delayed inserts in the last tick", n(0), '<span class="words">above</span> ' + n(0), NO_POINT],
                ["ids waiting for a body", n(12408), W.big(5_000_000), NO_POINT],
                ["disk free", q("3.19", "TB"), NO_POINT, q("51.7", "GB")]]
        say = (f"History credit {q('100', '%')}, steady for {q(6, 'h')}. The credit is the only knob the system turns by "
               "itself; it never slows live collection.")
    body = (W.say(say) + W.table(GOV_COLS, rows, form="plain", dense=True)
            + W.cap("“no point”: this input has none. Why the credit has this value: <code>bigbrotr status --why credit</code>"))
    return W.block("governor", "Governor", body, aside=f"tick {t('10:42:10')}{SEP}every {q(10, 's')}", source=ROWS, span=6)


MEM = [("clickhouse", "4.60", "5.32"), ("collect", "2.10", "2.40"), ("serve", "0.31", "0.60"), ("postgres", "0.20", "0.26"),
       ("census", "0.40", "1.07"), ("maintain", "0.22", "1.07"), ("tor", "0.09", "0.27")]


def memory_block(mode="ok"):
    rows = []
    for s, u, l in MEM:
        if mode == "fail" and s == "collect":
            rows.append([f"<code>{s}</code>", unk(), q(l, "GB"), unk()])
        else:
            rows.append([f"<code>{s}</code>", q(u, "GB"), q(l, "GB"), q(f"{float(u) / float(l) * 100:.0f}", "%")])
    body = (W.say(f"Budget {q(11, 'GB')} (<code>resources.memory</code>). The reading is cgroup "
                  "<code>memory.current</code>, not RSS.")
            + W.table([W.C("Service", "key"), W.C("Used", "num"), W.C("Limit", "num"), W.C("Of its limit", "num")], rows,
                      dense=True)
            + facts([("oom_kill", f"{n(0)} since start", None)]))
    return W.block("memory", "Memory", body, aside="status rows", source=ROWS, span=6)


GUARD_COLS = [W.C("Guard", "key"), W.C("Stops below, free", "num", r=True), W.C("What stops", "words", br=True)]
GUARDS = [["history guard", q("51.7", "GB"), "history, audit, import, rebuilds, compaction"],
          ["collection guard", q("41.3", "GB"), "every live subscription; sockets stay open"],
          ["engine refusal", q("31.0", "GB"), "ClickHouse refuses inserts; <code>InsertRejected</code> fires"]]


def disk_block(mode="ok"):
    if mode == "down":
        line = (f'<p class="disk-line">{unk()} <span class="muted">ClickHouse does not answer since {t(DOWN_SINCE)}</span></p>'
                + facts([("free", unk(), f"last known {q('3.19', 'TB')} at {t(DOWN_LAST)}"),
                         ("used by ClickHouse", unk(), f"last known {q(412, 'GB')} at {t(DOWN_LAST)}"),
                         ("growth", unk(), f"last known {q('+1.4', 'GB/day')} at {t(DOWN_LAST)}"),
                         ("history guard in", unk(), f"last known about {q('2,241', 'days')} at {t(DOWN_LAST)}")]))
        cap = f"The guards as last computed at {t(DOWN_LAST)}, from the partition sizes in ClickHouse."
    else:
        line = (f'<p class="disk-line"><span class="fig-num d">3.19</span>{fmt_unit("TB")} <span class="muted">free on '
                f'<code>./data</code></span></p>'
                + facts([("used by ClickHouse", q(412, "GB"), None),
                         ("growth", f"{q('+1.4', 'GB/day')}", "mean of the last 7 days"),
                         ("history guard in", f'about {q("2,241", "days")}, 6 years <span class="muted">est</span>',
                          "at the growth of the last 7 days")]))
        cap = (f"From <code>disk_free_min</code> = {q(31, 'GB')}, computed: {d('1.2')} × the largest partition. "
               "Partitions that can be dropped now: <code>bigbrotr status --why disk</code>")
    body = line + W.table(GUARD_COLS, GUARDS, size="mid", dense=True) + W.cap(cap)
    return W.block("disk", "Disk", body, aside="status row, ClickHouse system tables", source=ROWS, span=6)


def fmt_unit(u):
    return f'<span class="unit">&nbsp;{u}</span>'


def census_block(mode="ok"):
    h = (f"{W.lens('relay_health', 'up')} {n(1301)}{SEP}{W.lens('relay_health', 'flaky')} {n(61)}{SEP}"
         f"{W.lens('relay_health', 'down')} {n(120)}{SEP}{W.lens('relay_health', 'unknown')} {n(0)}")
    rnd = ((f"{d("1757")} at {t('10:35:02')}", f"round {d('1758')} waits: its rows cannot be written while ClickHouse does not answer") if mode == "down" else
           (f"{d("1758")} at {t('10:40:02')}", f"a round every {q(5, 'min')}; <code>open</code> and <code>read</code> "
            f"every {q(30, 'min')} per relay"))
    body = facts([
        ("round", rnd[0], rnd[1]),
        ("relays checked", f"{n(1482)} active on {n(1103)} addresses and {n(58)} CDN addresses", None),
        ("health", h, None),
        ("refuse this installation", n(3), None),
        ("candidates waiting", n(1184), "validated as they arrive"),
        ("canary", f"last probe {n(3)} of {n(3)} answered, DNS ok", f"pool of {n(9)}{SEP}a round counts at {n(2)} of {n(3)}"),
        ("NIP-66 publication", "<code>off</code>", None)])
    return W.block("census", "Census", body, aside="status row of <code>census</code>", source=ROWS, span=6)


def maintain_block(mode="ok"):
    if mode == "fail":
        body = facts([
            ("backup", f"<code>s3</code>{SEP}last ok {W.at('2026-12-08 03:00:14Z')}, {q(31, 'h')} ago",
             f"the run of {t('03:00:00')} failed: <code>s3: 403 Forbidden</code>; next try at {W.at('2026-12-10 03:00Z')}"),
            ("backup verify", f"{n(41)} of {n(112)} partitions this cycle{SEP}last failure none", None),
            ("scrub", f"day {n(22)} of {n(30)}{SEP}{n(0)} rows with a wrong id or signature", None),
            ("derived rebuilds", f"{n(0)} insert days marked", None),
            ("statistics", f"complete to {W.day('2026-12-08')}", None),
            ("clock offset", q(3, "ms"), None)])
    else:
        body = facts([
            ("backup", f"<code>s3</code>{SEP}last ok {t('03:00:14')}, {q(7, 'h')} {q(42, 'min')} ago{SEP}increment {q('17.6', 'GB')}",
             f"next at {W.at('2026-12-10 03:00Z')}"),
            ("backup verify", f"{n(41)} of {n(112)} partitions this cycle{SEP}last failure none", None),
            ("scrub", f"day {n(22)} of {n(30)}{SEP}{n(0)} rows with a wrong id or signature", None),
            ("derived rebuilds", f"{n(0)} insert days marked", None),
            ("statistics", f"complete to {W.day('2026-12-08')}", f"the day closes at {d('00:30Z')}"),
            ("clock offset", q(3, "ms"), "<code>ClockOffset</code> above 100 ms")])
    return W.block("maintain", "Maintain", body, aside=f"<code>maintain</code> {W.lens('role_state', 'idle')}", source=ROWS, span=6)


ROLE_COLS = [W.C("Role", "key"), W.C("State", "state", r=True), W.C("Since", "time"), W.C("Last sign of life", "num"),
             W.C("Now", "words", br=True)]
S_LISTEN = W.S.LISTEN


def role_rows(mode="ok"):
    if mode == "fail":
        collect = ["<code>collect</code>", W.lens("role_state", "stale"), W.at("2026-12-03 07:12:40Z"),
                   f"{q(4, 'min')} {q(8, 's')} {AGO}", f"no sign of life since {t(STALE_AT)}"]
    elif mode == "down":
        collect = ["<code>collect</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:40Z"), f"{q(4, 's')} {AGO}",
                   f"waits for ClickHouse and goes on by itself{SEP}reading paused{SEP}live sessions ended <code>interrupted</code>"]
    else:
        collect = ["<code>collect</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:40Z"), f"{q(4, 's')} {AGO}",
                   f"{n(1341)} relays live{SEP}{d('34.7')} new events per second"]
    census = (f"round {d("1757")} done at {t('10:35:02')}; round {d('1758')} waits for ClickHouse" if mode == "down"
              else f"round {d("1758")} done at {t('10:40:02')}")
    serve = (f"record pages answer <code>503 store-unavailable</code>{SEP}<code>/status</code> answers" if mode == "down"
             else f"<code>{W.esc(S_LISTEN)}</code>{SEP}<code>private</code>{SEP}{n(41)} requests per minute")
    maintain = ("jobs wait until ClickHouse answers" if mode == "down"
                else f"next: <code>backup</code> at {W.at('2026-12-10 03:00Z')}")
    return [collect,
            ["<code>census</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:40Z"), f"{q(7, 's')} {AGO}", census],
            ["<code>serve</code>", W.lens("role_state", "running"), W.at("2026-12-03 07:12:41Z"), f"{q(0, 's')} {AGO}", serve],
            ["<code>maintain</code>", W.lens("role_state", "idle"), W.at("2026-12-03 07:12:40Z"), f"{q(9, 's')} {AGO}", maintain]]


def roles_block(mode="ok"):
    body = (W.table(ROLE_COLS, role_rows(mode), size="mid")
            + W.cap(f"A role whose status row is older than 3 ticks ({q(30, 's')}) is <code>stale</code>: the verdict is "
                    "<code>fail</code>."))
    return W.block("roles", "Roles", body, aside="each row is the role's last status row", source=ROWS)


ALERT_COLS = [W.C("Alert", "key"), W.C("Severity", "val", r=True), W.C("Since", "time"), W.C("Rule", "words", br=True),
              W.C("Value", "words"), W.C("Fix", "words", br=True)]
RESOLVED_COLS = [W.C("Alert", "key"), W.C("Severity", "val", r=True), W.C("From", "time"), W.C("To", "time"),
                 W.C("Rule", "words", br=True), W.C("Value", "words", br=True)]
RULE = {
    "LiveLagHigh": f"live lag p95 above {q(5, 's')} for {q(5, 'min')}",
    "RoleDown": f"a role's status row older than 3 ticks ({q(30, 's')}), or more than {n(3)} restarts in {q(10, 'min')}",
    "BackupLate": f"a backup target is set and the last good backup is more than {q(26, 'h')} old",
}


def alerts_block(firing=(), warnings_=(), resolved=None, notify=None, source=None, early=None):
    parts = [f'<h3 class="minor">Firing: <span class="d">{len(firing)}</span></h3>']
    parts.append(W.table(ALERT_COLS, list(firing), size="wide", extra_cls="alerts") if firing else W.say("No alert is firing."))
    # when the early signs cannot be evaluated, their count is unknown, never 0
    wn = f'{unk()} for <span class="d">2</span>' if early else f'<span class="d">{len(warnings_)}</span>'
    parts.append(f'<h3 class="minor">Warnings, which wake nobody: {wn}</h3>')
    parts.append(W.table(ALERT_COLS, list(warnings_), size="wide", extra_cls="alerts") if warnings_ else
                 W.say((early or "Neither <code>PartsHigh</code> nor <code>ChainSlow</code> is firing.") + " They are early signs, apart from "
                       "the alerts above: they come about half an hour before <code>LiveLagHigh</code>."))
    res = resolved if resolved is not None else [
        ["<code>LiveLagHigh</code>", sev("warn"), W.at("2026-12-09 03:30:20Z"), W.at("2026-12-09 03:36:02Z"),
         RULE["LiveLagHigh"], f"<span class='nowrap'>live p95 {q('6.2', 's')}{SEP}{doc('LiveLagHigh', 'live-lag-high')}</span>"]]
    parts.append(f'<h3 class="minor">Resolved in the last {q(24, "h")}: <span class="d">{len(res)}</span></h3>')
    parts.append(W.table(RESOLVED_COLS, res, size="wide", extra_cls="alerts") if res else W.say("None."))
    parts.append(facts([
        ("notify", notify or f"<code>on</code>{SEP}last sent {t('03:36:02')} ({W.mark('ok')}delivered)", "never the URL"),
        ("heartbeat", "<code>off</code>", "a setup gap, not a warning")], cls="setup"))
    return W.block("alerts", "Alerts", "".join(parts),
                   aside="evaluated by <code>maintain</code> each tick; the same names as <code>bigbrotr status</code>",
                   source=source or ALERT_ROWS)


def blocks(mode):
    if mode == "fail":          # the four blocks of collect's status row are one block that says why they are empty
        return W.grid(stale_rows_block(), memory_block(mode), disk_block(mode), census_block(mode), maintain_block(mode))
    return W.grid(lag_block(mode), chain_block(mode), collect_block(mode), governor_block(mode), memory_block(mode),
                  disk_block(mode), census_block(mode), maintain_block(mode))


def stale_rows_block():
    """Lag, chain, collect and governor all come from the status row of collect: when it is stale, one block says so."""
    body = W.say(W.unknown(f"no sign of life since {t(STALE_AT)}") + ": Lag per stage, Chain, Collect and Governor "
                 "come from the status row of <code>collect</code>. Its last values are not current, so they are not shown.")
    return W.block("collect", "Lag, chain, collect, governor", body, aside="status row of <code>collect</code>",
                   source=ROWS, span=12)


ROLES_UP = f"{n(4)} of {n(4)}: {n(3)} running, {n(1)} idle"


def normal_body():
    return title() + summary(roles=ROLES_UP) + blocks("ok") + roles_block() + alerts_block()


# ---------------------------------------------------------------- ClickHouse down
def store_down_body():
    figs = [
        ("Relays live", n(0), f"reading paused at {t('10:36:41')}: live sessions ended <code>interrupted</code>"),
        ("New events per second", unk(), f"last known {d('34.7')} at {t('10:36:39')}{SEP}copies per "
                                                         f"second: last known {d('336')}"),
        ("Receive → queryable, p95", f"{q(330, 's')}", f"and growing: nothing acknowledged since {t('10:36:39')}"),
        ("Stored", W.big(1_284_090_118), f"events, last known at {t('10:36:39')}{SEP}{W.big(9_412_501_402)} sightings"),
    ]
    note = W.notice("warn", f"ClickHouse does not answer since {t(DOWN_SINCE)} ({q(5, 'min')} {q(29, 's')})",
                    "This page reads PostgreSQL, so the roles and the alerts are current. The numbers of the record show "
                    "their last known value with its time. <code>collect</code> waits: the epoch that is not acknowledged "
                    "holds its permits, reading is paused and the live sessions end <code>interrupted</code>. When the "
                    "engine answers, each relay asks its gap again as <code>req</code>. Lost: the live arrival times of the gap.",
                    ways=["docker compose ps clickhouse", "docker compose logs clickhouse --tail 50", "bigbrotr doctor"],
                    sr="Warning")
    firing = [["<code>LiveLagHigh</code>", sev("warn"), W.at("2026-12-09 10:41:41Z"), RULE["LiveLagHigh"],
               f"live p95 {q(330, 's')}",
               f"<code>bigbrotr status --stages</code> names the slow <span class='nowrap'>stage{SEP}{doc('LiveLagHigh', 'live-lag-high')}</span>"]]
    return (title() + note
            + summary("warn", "LiveLagHigh", f"Live p95 above {q(5, 's')} for {q(5, 'min')}: the engine does not write.",
                      ["bigbrotr status --stages"], figs=figs, roles=ROLES_UP, alerts=f"{n(1)} firing, <code>warn</code>")
            + blocks("down") + roles_block("down")
            + alerts_block(firing, notify=f"<code>on</code>{SEP}last sent {t('10:41:41')} ({W.mark('ok')}delivered)",
                           early=f"<code>PartsHigh</code>, <code>ChainSlow</code>: {unk()}, ClickHouse does not answer since {t('10:36:41')}."))


# ---------------------------------------------------------------- fail: a stale role and a critical alert
def fail_body():
    lost = unk()
    figs = [
        ("Relays live", lost, f"no sign of life of <code>collect</code> since {t(STALE_AT)}"),
        ("New events per second", lost, f"no sign of life of <code>collect</code> since {t(STALE_AT)}"),
        ("Receive → queryable, p95", lost, f"no sign of life of <code>collect</code> since {t(STALE_AT)}"),
        ("Stored", W.big(1_284_101_902), f"events{SEP}{W.big(9_412_640_118)} sightings, counted at {t('10:42:00')}: "
                                         f"no new row since {t('10:38:04')}"),
    ]
    firing = [
        ["<code>RoleDown</code>", sev("critical"), W.at("2026-12-09 10:38:32Z"), RULE["RoleDown"],
         f"<code>collect</code>: status row <span class='nowrap'>{q(4, 'min')} {q(8, 's')}</span> old",
         f"<code>docker compose ps</code>{SEP}<code>docker compose logs collect</code>{SEP}{doc('RoleDown', 'role-down')}"],
        ["<code>BackupLate</code>", sev("warn"), W.at("2026-12-09 05:00:14Z"), RULE["BackupLate"],
         f"last backup {q(31, 'h')} ago",
         f"<code>bigbrotr backup run</code> shows the error; <code>bigbrotr backup list</code> shows the last <span class='nowrap'>copies{SEP}{doc('BackupLate', 'backup-late')}</span>"]]
    note = W.notice("err", f"<code>collect</code>: no sign of life since {t(STALE_AT)}",
                    "Its status row is older than 3 ticks. The blocks that come from that row show no value: its last "
                    "values are not current.", sr="Error")
    return (title() + note
            + summary("fail", "RoleDown",
                      f"a stale role: <code>collect</code>", ["docker compose ps", "docker compose logs collect"], figs=figs,
                      roles=f"{n(3)} of {n(4)}: {n(2)} running, {n(1)} idle{SEP}<code>collect</code> <code>stale</code>",
                      alerts=f"{n(2)} firing: {n(1)} <code>critical</code>, {n(1)} <code>warn</code>")
            + roles_block("fail")
            + alerts_block(firing, notify=f"<code>on</code>{SEP}last sent {t('10:38:32')} ({W.mark('ok')}delivered)",
                           early=f"<code>PartsHigh</code>, <code>ChainSlow</code>: {unk()}, no sign of life of <code>collect</code> since {t(STALE_AT)}.")
            + blocks("fail"))


# ---------------------------------------------------------------- first start
def first_body():
    roles = [
        ["<code>collect</code>", W.lens("role_state", "running"), W.at("2026-12-09 10:41:04Z"), f"{q(3, 's')} {AGO}",
         f"{n(41)} of {n(50)} relays connected"],
        ["<code>census</code>", W.lens("role_state", "running"), W.at("2026-12-09 10:41:04Z"), f"{q(6, 's')} {AGO}",
         "first round running"],
        ["<code>serve</code>", W.lens("role_state", "running"), W.at("2026-12-09 10:41:05Z"), f"{q(0, 's')} {AGO}",
         f"<code>{W.esc(S_LISTEN)}</code>{SEP}<code>private</code>"],
        ["<code>maintain</code>", W.lens("role_state", "idle"), W.at("2026-12-09 10:41:04Z"), f"{q(8, 's')} {AGO}",
         f"next: <code>statistics</code> at {W.at('2026-12-10 00:30Z')}"]]
    nk = '<span class="words">—</span>'                     # web.md#status, first start: a count that is not known yet shows "—"
    figs = [("Relays live", n(41), f"of {n(50)}{SEP}{n(9)} connecting"),
            ("New events per second", nk, "no event has arrived"),
            ("Receive → queryable, p95", nk, "needs the first epoch"),
            ("Stored", nk, "no events stored yet")]
    return (title() + first_start_block()
            + W.block("summary", "In numbers", W.figs(figs, "Status in short"), source=FIRST_ROWS)
            + first_blocks()
            + W.block("roles", "Roles", W.table(ROLE_COLS, roles, size="mid"), aside="each row is the role's last status row",
                      source=FIRST_ROWS)
            + alerts_block(resolved=[], notify="<code>off</code>", source=FIRST_ALERTS))


# the blocks of the first start (web.md#status): only the summary is a list; every other block is there, and a value
# that is not known yet shows "—" with the reason (web.md#states, "no fake zeros")
FIRST_AT = "2026-12-09 10:41:30Z"
FIRST_ROWS = W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True, when=W.at(FIRST_AT))
FIRST_ALERTS = W.src(["PostgreSQL: alert_state"], json="/v1/status", pg=True, when=W.at(FIRST_AT))


def first_blocks():
    nk = '<span class="words">—</span>'
    lag = W.say("No epoch has closed yet: each stage shows “—” until the first one.") + W.table([W.C("Stage", "words"), W.C("Seconds", "num", r=True), W.C("What it is", "words", br=True)],
                  [[s, nk, w] for s, w in (("socket → admitted", "check and dedupe of each copy"),
                                           ("admitted → epoch closed", f"about the epoch: one write each {q(2, 's')}"),
                                           ("epoch → chain acknowledged", "the engine writes the epoch"),
                                           ("acknowledged → derived", "the read indexes have the rows"))]
                  + [["<b>receive → queryable, p95</b>", nk, f"<code>LiveLagHigh</code> above {q(5, 's')} for {q(5, 'min')}"]],
                  size="mid", dense=True)
    chain = facts([("chain time", nk, "needs the first epoch"), ("repeated bodies", nk, None),
                   ("dedupe map", nk, "no copy yet"), ("read pauses", f"{n(0)} in the last {q(10, 'min')}", None)])
    coll = facts([("live sockets", n(41), f"of {n(50)} relays{SEP}{n(9)} connecting"),
                  ("history sockets", n(0), f"history starts when live is stable (about {q(1, 'min')})"),
                  ("paused (rate limit)", n(0), None), ("refuse this installation", n(0), None),
                  ("daily revisit only", n(0), None), ("history download", nk, "not started"),
                  ("ids waiting for a body", n(0), None), ("sessions open", n(41), "live"),
                  ("ended in the last hour", n(0), None),
                  ("oldest open window", nk, f"history queued for {n(50)} relays"), ("hot partitions", nk, "no partition yet")])
    NP = '<span class="muted words">no point</span>'      # this input has no such point; "—" is a value not known yet
    gov = (W.say("History credit not computed yet: history has not started.")
           + W.table(GOV_COLS, [["parts in the busiest partition", nk, n(300), n(600)], ["merge pool use", nk, d("0.9"), NP],
                                ["chain time per epoch", nk, q("50", "%"), NP],
                                ["delayed inserts in the last tick", n(0), '<span class="words">above</span> ' + n(0), NP],
                                ["ids waiting for a body", n(0), W.big(5_000_000), NP],
                                ["disk free", q("3.61", "TB"), NP, q("16.7", "GB")]], form="plain", dense=True)
           + W.cap("“no point”: this input has none. The disk point is the history guard, from the floor of "
                   f"{q(10, 'GB')}: there is no partition yet."))
    mem_rows = [[f"<code>{s}</code>", q(u, "GB"), q(l, "GB"), q(f"{float(u) / float(l) * 100:.0f}", "%")] for s, u, l in
                [("clickhouse", "0.90", "3.01"), ("collect", "0.41", "1.36"), ("serve", "0.05", "0.34"),
                 ("postgres", "0.08", "0.15"), ("census", "0.12", "1.07"), ("maintain", "0.08", "1.07")]]
    mem = (W.say(f"Budget {q(7, 'GB')} (<code>bigbrotr.toml</code>: the computed need {q('6.1', 'GB')}, rounded up to a "
                 "whole GB). The reading is cgroup <code>memory.current</code>, not RSS.")
           + W.table([W.C("Service", "key"), W.C("Used", "num"), W.C("Limit", "num"), W.C("Of its limit", "num")], mem_rows,
                     dense=True)
           + facts([("oom_kill", f"{n(0)} since start", None)]))
    disk = (f'<p class="disk-line"><span class="fig-num d">3.61</span>{fmt_unit("TB")} <span class="muted">free on '
            f'<code>./data</code></span></p>'
            + facts([("used by ClickHouse", q("0.2", "GB"), None), ("growth", nk, f"needs {q(7, 'days')} of data"),
                      ("history guard in", nk, "needs the growth")])
            + W.table(GUARD_COLS, [[g[0], q(v, "GB"), g[2]] for g, v in zip(GUARDS, ("16.7", "13.3", "10.0"))], size="mid", dense=True)
            + W.cap(f"No partition yet: the guards come from the floor of {q(10, 'GB')} (<code>disk_free_min = \"auto\"</code>)."))
    cen = facts([("round", f"{n(1)} running", f"started {t('10:41:04')}; <code>open</code> and <code>read</code> every {q(30, 'min')} per relay"),
                 ("relays checked", f"{n(0)} of {n(50)}", "the seed list"),
                 ("health", f"{W.lens('relay_health', 'unknown')} {n(50)}", "no round has ended"),
                 ("refuse this installation", n(0), None), ("candidates waiting", n(0), "validated as they arrive"),
                 ("canary", nk, "the first probe runs with the first round"), ("NIP-66 publication", "<code>off</code>", None)])
    mnt = facts([("backup", "<code>none</code>", "a setup gap: <code>BIGBROTR_BACKUP_URL</code> is not set"),
                 ("backup verify", nk, "no backup"), ("scrub", nk, "no partition yet"),
                 ("derived rebuilds", f"{n(0)} insert days marked", None),
                 ("statistics", "no complete insert day yet", f"the first closes at {W.at('2026-12-10 00:30Z')}"),
                 ("clock offset", q(3, "ms"), "<code>ClockOffset</code> above 100 ms")])
    col = "status row of <code>collect</code>"
    return W.grid(W.block("lag", "Lag per stage", lag, aside=col, source=FIRST_ROWS, span=6),
                  W.block("chain", "Chain", chain, aside=col, source=FIRST_ROWS, span=6),
                  W.block("collect", "Collect", coll, aside=col, source=FIRST_ROWS, span=6),
                  W.block("governor", "Governor", gov, aside=f"tick {t('10:41:30')}{SEP}every {q(10, 's')}", source=FIRST_ROWS, span=6),
                  W.block("memory", "Memory", mem, aside="status rows", source=FIRST_ROWS, span=6),
                  W.block("disk", "Disk", disk, aside="status row, ClickHouse system tables", source=FIRST_ROWS, span=6),
                  W.block("census", "Census", cen, aside="status row of <code>census</code>", source=FIRST_ROWS, span=6),
                  W.block("maintain", "Maintain", mnt, aside=f"<code>maintain</code> {W.lens('role_state', 'idle')}",
                          source=FIRST_ROWS, span=6))


FIRST_OFF = {"Events": "no event is stored yet", "Coverage": "no history session has ended yet", "Statistics": "the first complete insert day is 2026-12-09",
             "Map": "the census has not finished its first round"}


def pages():
    return [
        W.Page("status.html", "/status", "Status", normal_body(), place="Status", json="/v1/status",
               cli="bigbrotr status", script=True, state="a healthy installation, one setup gap"),
        W.Page("status-first-start.html", "/status", "Status", first_body(), place="Status", json="/v1/status",
               cli="bigbrotr status", script=True, as_of='<span class="words">—</span>', disabled=FIRST_OFF,
               state="the first minutes of a new installation"),
        W.Page("status-store-down.html", "/status", "Status", store_down_body(), place="Status", json="/v1/status",
               cli="bigbrotr status", script=True, verdict="warn", verdict_reason="LiveLagHigh",
               as_of_words=f"last data as of {W.at('2026-12-09 10:36:39Z')}{SEP}ClickHouse does not answer",
               state="ClickHouse does not answer: the page reads PostgreSQL"),
        W.Page("status-fail.html", "/status", "Status", fail_body(), place="Status", json="/v1/status",
               cli="bigbrotr status", script=True, verdict="fail", verdict_reason="RoleDown", as_of=W.at("2026-12-09 10:38:04Z"),
               state="a stale role and a critical alert: verdict fail"),
    ]
