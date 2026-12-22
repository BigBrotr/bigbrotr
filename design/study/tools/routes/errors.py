"""The pages of an error (api.md#errors, web.md#states): each says what is missing, why, and what to do, and ends
with the same answer as `application/problem+json`, the body that the API gives for the same request.

Files: not-found.html (404), error.html (503 store-unavailable), busy.html (503 busy), rate-limited.html (429),
token-required.html (401 in private mode), token-required-operator.html (401 for the operator view in public mode).
"""
import json

import sample as S
import web as W
from web import SEP, d, n, q


def facts(rows, cls=""):
    """Facts whose values are words with values in them: the words in the text face, each value in mono (W.d, W.q)."""
    return W.facts([(r[0], r[1], r[2] if len(r) > 2 else None, True) for r in rows], cls=cls)

RID = "01JEZ7B1Q0D5F8T2W6H4Y9M3KC"


def problem(doc, rid=None):
    """The problem document, printed as the API prints it. Each request has its own id (api.md: one x-request-id per
    response): by default a ULID made from the document, so two pages never share one."""
    if rid is None:
        import hashlib
        h = int(hashlib.sha256(json.dumps(doc, sort_keys=True).encode()).hexdigest(), 16)
        tail = "".join("0123456789ABCDEFGHJKMNPQRSTVWXYZ"[(h >> (5 * i)) & 31] for i in range(19))
        rid = RID[:7] + tail
    body = json.dumps(dict(format="bigbrotr.problem/1", **doc, request_id=rid), indent=2, ensure_ascii=False)
    return W.block("problem", "The same answer as JSON", f'<pre class="code" data-lang="json">{W.esc(body)}</pre>',
                   aside="<code>application/problem+json</code>")


def ways(lead, *commands):
    """Commands in the one form of a notice: each on its own line, in ink."""
    return f'<p class="ways">{lead}' + "".join(f"<code>{W.esc(c)}</code>" for c in commands) + "</p>"


def head(title, status, typ, sub=None):
    return W.title(title, sub=[f"HTTP {d(status)}", f"type <code>{typ}</code>"] + (sub or []))


def not_found_body():
    path = "/relay/wss/relay.damus.io"
    return (head("No page has this address", 404, "not-found")
            + '<div class="state-page">'
            + W.lede(f"Did you mean {W.a('/relays/wss/relay.damus.io', '<code>/relays/wss/relay.damus.io</code>')}? "
                     f"The address <code>{path}</code> has no page.")
            + W.block("places", "Pages that exist", W.marks([
                ("·", [W.a("/relays", "Relays") + ": every relay, with filters; a relay page is "
                       "<code>/relays/wss/</code> and its host"]),
                ("·", [W.a("/events", "Events") + ": events by filter; one event is <code>/events/</code> and any id form"]),
                ("·", [W.a("/stats", "Statistics") + ": one page per question, by theme"]),
                ("·", [W.a("/kinds", "Kinds") + ": one page per kind, <code>/kinds/</code> and its number"]),
                ("·", [W.a("/about", "About") + ": who runs this installation, and how a number is counted"]),
                ("·", ["The box at the top opens an event, an author, a relay or a kind by its identifier."])]))
            + problem({"type": "/docs/problems#not-found", "title": "No page has this address", "status": 404,
                       "detail": f"no route {path}", "fix": []})
            + "</div>")


def error_body():
    return (head("ClickHouse does not answer", 503, "store-unavailable", [f"route <code>/events</code>"])
            + '<div class="state-page">'
            + W.notice("warn", f"Since {d('10:36:41Z')}: this list cannot be read",
                       "This list is read from ClickHouse, and it keeps no last value: a list of events changes with "
                       "every write. <code>collect</code> waits: reading is paused and the live sessions end "
                       "<code>interrupted</code>; when the engine answers, each relay asks its gap again as <code>req</code>. "
                       "Lost: the live arrival times of the gap.", sr="Warning")
            + W.grid(
                W.block("still", "What still answers", W.marks([
                    (W.mark("ok", "answers"), [W.a("/status", "Status") + ": the roles and the alerts, read from PostgreSQL."]),
                    (W.mark("ok", "answers"), [W.a("/config", "Configuration") + ": read from PostgreSQL and the file."]),
                    (W.mark("ok", "answers"), [W.a("/about", "About") + ": the meta document of this installation."]),
                    (W.mark("ok", "answers"), ["The home: the last numbers <code>serve</code> keeps in memory, with their "
                                               "<code>as_of_ms</code>."]),
                    (W.unknown(""), ["Every other page reads ClickHouse and answers <code>503 store-unavailable</code>: the events, "
                                     "the relays, the coverage and the statistics are <b>unknown now</b>, not zero."])]),
                    source=W.src(["PostgreSQL: status rows"], json="/v1/status", pg=True, when=W.at("2026-12-09 10:42:10Z")),
                    span=6),
                W.block("next", "Ways forward", W.say(
                    W.a("/events", "Load this page again") + " in a minute. Nothing else is needed when ClickHouse comes back.")
                    + ways("If you run this installation, see why:", "docker compose ps clickhouse", "docker compose logs clickhouse --tail 50",
                           "bigbrotr doctor"), span=6))
            + problem({"type": "/docs/problems#store-unavailable", "title": "ClickHouse does not answer", "status": 503,
                       "detail": "ClickHouse does not answer since 2026-12-09T10:36:41Z", "fix": ["see /v1/status"]})
            + "</div>")


def busy_body():
    return (head("The query queue is full", 503, "busy", ["route <code>/stats/overlap</code>"])
            + '<div class="state-page">'
            + W.lede(f"<b>Too many queries at once.</b> Every query of anonymous visitors waits in one queue, and it holds "
                     f"{n(64)} now. Try again in {q(5, 's')}; the page asks the browser to wait as long "
                     "(<code>Retry-After</code>).")
            + W.block("next", "Ways forward", W.marks([
                ("1", [W.a("/stats/overlap", "Load this page again") + f" in {q(5, 's')}."]),
                ("2", ["A token holder has a queue of its own: " + W.a("/login", "operator login") + "."])]))
            + problem({"type": "/docs/problems#busy", "title": "The query queue is full", "status": 503,
                       "detail": "the queue of the anonymous class holds 64 queries", "fix": ["wait for Retry-After: 5"]})
            + "</div>")


def rate_body():
    return (head("A quota is used up", 429, "rate-limited", ["route <code>/events</code>"])
            + '<div class="state-page">'
            + W.lede(f"<b>The quota of your address is used.</b> Anonymous visitors of this public installation may read "
                     f"{W.q("200", "M")} rows a minute from one address, and at most {n(4)} requests at once. "
                     f"It comes back in {q(41, 's')}.")
            + W.block("why", "Why a quota", W.say(
                "A quota counts rows read, not requests: a lookup by id costs a few thousand rows, a scan millions. "
                "It keeps one visitor from spending the disk and the processor of the installation.")
                + facts([("quota", f"{W.q("200", "M")} rows a minute", "per IPv4 address or IPv6 /64", True),
                           ("used", f"{W.q('200', 'M')} of {W.q('200', 'M')} rows this minute", None, True),
                           ("back in", q(41, "s"), "<code>Retry-After</code>", True)]))
            + W.block("next", "Ways forward", W.marks([
                ("1", [W.a("/events", "Load this page again") + f" in {q(41, 's')}."]),
                ("2", ["A token holder has the quota of its token, not of its address: " + W.a("/login", "operator login") + "."])]))
            + problem({"type": "/docs/problems#rate-limited", "title": "A quota is used up", "status": 429,
                       "detail": "the quota of this address is used: 200 M rows per minute", "fix": ["wait for Retry-After: 41"]})
            + "</div>")


def token_body(operator_view=False):
    if operator_view:
        lede = ("<b>The status page needs a token, in both access modes.</b> This installation is public: its other "
                "pages are open to everyone. The operator view (status and configuration) is not.")
        route = "/status"
    else:
        lede = ("<b>This installation is private.</b> In <code>private</code> mode every page needs a token. If you run "
                "it, log in with the token that <code>bigbrotr init</code> wrote.")
        route = "/relays"
    return (head("A token is required", 401, "token-required", [f"route <code>{route}</code>"])
            + '<div class="state-page">'
            + W.lede(lede)
            + W.block("login", "Log in", W.marks([
                ("·", [W.a("/login", "Operator login") + ": paste the token."]),
                ("·", ["On the host, <code>bigbrotr open</code> prints a link that logs this browser in."])]))
            + problem({"type": "/docs/problems#token-required", "title": "A token is required", "status": 401,
                       "detail": f"{route} needs a token", "fix": ["Authorization: Bearer …", "or log in at /login"]})
            + "</div>")


def pages():
    anon_public = dict(operator=False, public=True)
    return [
        W.Page("not-found.html", "/relay/wss/relay.damus.io", "Not found", not_found_body(), status=404,
               state="an address that is no page"),
        W.Page("error.html", "/events", "Record unavailable", error_body(), status=503, verdict="warn",
               verdict_reason="LiveLagHigh",
               as_of_words=f"last data as of {W.at('2026-12-09 10:36:39Z')}{SEP}ClickHouse does not answer",
               state="ClickHouse does not answer on a page with no last value"),
        W.Page("busy.html", "/stats/overlap", "Busy", busy_body(), status=503, state="the query queue is full",
               **anon_public),
        W.Page("rate-limited.html", "/events", "Rate limited", rate_body(), status=429,
               state="the quota of an anonymous address is used", **anon_public),
        W.Page("token-required.html", "/relays", "Token needed", token_body(), status=401,
               state="an anonymous visitor in private mode", operator=False, public=False),
        W.Page("token-required-operator.html", "/status", "Token needed", token_body(True), status=401,
               state="an anonymous visitor asks for the operator view in public mode", **anon_public),
    ]
