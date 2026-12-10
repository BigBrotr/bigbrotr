"""Status (`/status`, operator): the verdict, the numbers that matter, the stages, the roles, the alerts
(web.md#status). It reads PostgreSQL, so it answers when ClickHouse is down.

Files: status.html, status-first-start.html, status-store-down.html, status-fail.html.
"""
import web as W
from web import SEP, d, n, q


def first_start_block(on_home=False):
    """The first-start list: the summary of the status page in the first minutes, the same text as
    `bigbrotr status` (web.md#status). The home shows it to a token holder in place of the overview."""
    items = [
        (W.mark("ok", "done"), ["ClickHouse reachable" + SEP + "migrations applied" + SEP + "users <code>reader</code> and "
                                "<code>reader_public</code> exist"]),
        (W.mark("ok", "done"), [f"PostgreSQL reachable{SEP}migrations applied{SEP}relay registry has {n(50)} relays (seed list)"]),
        (W.mark("ok", "done"), [f"<code>collect</code> running since {d('10:41:04Z')}{SEP}memory {q('1.64', 'GB')} of "
                                f"{q('6.1', 'GB')} (computed need)"]),
        (_half(), [f"Connecting{SEP}{n(41)} of {n(50)} relays connected",
                   f"<code>wss://relay.primal.net</code>: TLS handshake, attempt {d(2)}"]),
        (_half(), [f"History queued for {n(50)} relays{SEP}window from <code>since = \"all\"</code>",
                   f"starts when live is stable (about {q(1, 'min')})"]),
        (W.mark("ok", "done"), [f"<code>census</code> running{SEP}open and read checks every {q(30, 'min')}{SEP}candidates from "
                                "events are validated as they arrive"]),
        (W.mark("ok", "done"), ["Provenance on (<code>provenance = \"all\"</code>): each event will show which relays had it "
                                "and when."]),
        (_ring(), [f"setup: backup <code>none</code>{SEP}notify <code>off</code>{SEP}heartbeat <code>off</code>",
                   "These do not change the verdict; alerts reach nobody outside this page. Set "
                   "<code>BIGBROTR_BACKUP_URL</code>, write the secret files <code>notify_url</code> and "
                   "<code>heartbeat_url</code> (<a href=\"https://bigbrotr.com/docs/0.6/monitoring\">monitoring</a>), then "
                   "<code>./bigbrotr config env</code> and <code>docker compose up -d</code>."]),
    ]
    body = (W.lede("No events stored yet. Live subscriptions are open; the first events usually arrive within seconds "
                   f"and become queryable about {q('2 to 4', 's')} after they arrive (one write epoch plus indexing).")
            + W.marks(items)
            + W.facts([("What you asked for", f"relays <code>discovered</code>{SEP}store <code>full</code>{SEP}encrypted "
                        f"<code>lean</code>{SEP}since <code>all</code>{SEP}memory <code>computed</code>", None, True),
                       ("From a terminal", "<code>bigbrotr status --watch</code>" + SEP + "<code>bigbrotr relay list</code>"
                        + SEP + "<code>bigbrotr config check</code>", None, True)])
            + W.cap("No fake zeros: a count that is not known yet shows “—”."))
    head = "Welcome. Collection has started." if not on_home else "Collection has started"
    return W.block("first-start", head, body, aside=f"started {q(26, 's')} ago{SEP}refreshes every {q(10, 's')}",
                   source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True,
                                when=W.at("2026-12-09 10:41:30 UTC")))


def _half():
    return W.signs.use("lens-half", "lens") + '<span class="sr">in progress</span>'


def _ring():
    return W.signs.use("lens-ring", "lens") + '<span class="sr">not set up</span>'


def pages():
    return []
