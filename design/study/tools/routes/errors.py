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
    """One page for every address that reads ClickHouse, the home too: what is away, since before when, what still answers."""
    detail = "ClickHouse, the database of the events and of the statistics, did not answer the read"
    return (head("ClickHouse does not answer", 503, "store-unavailable")
            + '<div class="state-page">'
            + W.lede(f"{detail}. Try again in {q(60, 's')}.")
            + W.say(f"It had stopped answering before {W.at('2026-12-09 10:37Z')}.")
            + W.block("next", "Ways forward", W.marks([
                ("·", ["What this page shows is <b>unknown now</b>, not zero. When the store answers again, so does the page: "
                       "nothing else is needed."]),
                ("·", [W.a("/about", "About") + " still answers, and so do " + W.a("/status", "Status") + " and "
                       + W.a("/config", "Configuration") + "."]),
                ("·", ["If you run this installation, <code>bigbrotr doctor</code> says why."])]))
            + problem({"type": "/docs/problems#store-unavailable", "title": "ClickHouse does not answer", "status": 503,
                       "detail": detail, "fix": ["see bigbrotr status"], "engine": "clickhouse", "retry_after_s": 60})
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
            + W.lede(f"<b>Your quota is used.</b> Anonymous visitors of this public installation may read "
                     f"{W.q("200", "M")} rows a minute from one site, and at most {n(4)} requests at once. "
                     f"It comes back in {q(41, 's')}.")
            + W.block("why", "Why a quota", W.say(
                "A quota counts rows read, not requests: a lookup by id costs a few thousand rows, a scan millions. "
                "It keeps one visitor from spending the disk and the processor of the installation.")
                + facts([("quota", f"{W.q("200", "M")} rows a minute", "per site: an IPv4 address, or the /48 of an IPv6 address", True),
                           ("used", f"{W.q('200', 'M')} of {W.q('200', 'M')} rows this minute", None, True),
                           ("back in", q(41, "s"), "<code>Retry-After</code>", True)]))
            + W.block("next", "Ways forward", W.marks([
                ("1", [W.a("/events", "Load this page again") + f" in {q(41, 's')}."]),
                ("2", ["A token holder has the quota of its token, not of its site: " + W.a("/login", "operator login") + "."])]))
            + problem({"type": "/docs/problems#rate-limited", "title": "A quota is used up", "status": 429,
                       "detail": "the quota of this site is used: 200 M rows per minute", "fix": ["wait for Retry-After: 41"]})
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
        W.Page("error.html", "/", "ClickHouse does not answer", error_body(), status=503, verdict="warn",
               verdict_reason="LiveLagHigh",
               as_of_words=f"last data as of {W.at('2026-12-09 10:36:39Z')}{SEP}ClickHouse does not answer",
               state="ClickHouse does not answer: the page of every address that reads it"),
        W.Page("busy.html", "/stats/overlap", "Busy", busy_body(), status=503, state="the query queue is full",
               **anon_public),
        W.Page("rate-limited.html", "/events", "Rate limited", rate_body(), status=429,
               state="the quota of an anonymous reader is used", **anon_public),
        W.Page("token-required.html", "/relays", "Token needed", token_body(), status=401,
               state="an anonymous visitor in private mode", operator=False, public=False),
        W.Page("token-required-operator.html", "/status", "Token needed", token_body(True), status=401,
               state="an anonymous visitor asks for the operator view in public mode", **anon_public),
    ]
