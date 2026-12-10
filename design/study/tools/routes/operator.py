"""Configuration (`/config`, operator), About this instance (`/about`) and the token login (`/login`, `/logout`)
(web.md#config, #about, #access; api.md#res-status, #res-meta, #access).

Files: config.html, config-restart.html, about.html, login.html, login-refused.html.
"""
import sample as S
import web as W
from web import C, SEP, d, n, q


def facts(rows, cls=""):
    """Facts whose values are words with values in them: the words in the text face, each value in mono (W.d, W.q)."""
    return W.facts([(r[0], r[1], r[2] if len(r) > 2 else None, True) for r in rows], cls=cls)

CFG_ROWS = W.src(["PostgreSQL: status rows"], json="/v1/config", pg=True)


def origin(o):
    return f"<code>{o}</code>" if o.startswith("bigbrotr.toml") else o


ENCRYPTED = ["4", "13", "445", "1059", "1234", "7374-7376", "10013", "17375", "30024", "31234"]

# key, value, origin: the default installation of config.md#config-check, at 0.6.0
KEYS = [
    ("collect.relays", f"<code>discovered</code> → {n(1482)} collected relays", "bigbrotr.toml:9"),
    ("collect.networks", "<code>clearnet</code>", "default"),
    ("collect.since", "<code>all</code>", "default"),
    ("collect.keep", "<code>off</code>", "default"),
    ("collect.provenance", "<code>all</code>", "default"),
    ("collect.default", "<code>full</code>", "default"),
    ("collect.kinds.encrypted", "<code>lean</code> → " + ", ".join(d(k) for k in ENCRYPTED), "default"),
    ("ephemeral kinds", f"<code>skip</code> → {d('20000-29999')}", "default"),
    ("collect.auth", "<code>off</code>", "default"),
    ("census.publish.enabled", "<code>false</code>", "default"),
    ("serve.access", "<code>private</code>", "default"),
    ("serve.allowed_origins", "none", "default"),
    ("resources.memory", q(11, "GB"), "bigbrotr.toml:43"),
    ("resources.connections", f"{n(1882)} → {n(1482)} live + {n(400)} history", "computed: active relays, bandwidth"),
    ("resources.disk_free_min", q(31, "GB"), f"computed: auto, {d('1.2')} × the largest partition ({q(26, 'GB')})"),
    ("resources.bandwidth", q(5, "MB/s"), "default"),
    ("resources.transfer_per_month", "no limit", "default"),
]


def keys_block(stale=False):
    # in the restart state the file sets census.publish.enabled; census still runs the hash from before the edit
    edited = {"census.publish.enabled": ("<code>true</code>", "bigbrotr.toml:31")} if stale else {}
    rows = [[f"<code>{k}</code>", edited.get(k, (v, o))[0], origin(edited.get(k, (v, o))[1])] for k, v, o in KEYS]
    body = W.table([C("Key", "key"), C("Value", "words", br=True), C("Origin", "words")], rows, size="wide", dense=True)
    return W.block("keys", "The file in force", body, aside=f"<code>bigbrotr.toml</code>{SEP}hash {d(S.CONFIG)}",
                   source=CFG_ROWS)


def derived_block():
    body = facts([
        ("memory", f"{q(11, 'GB')} → clickhouse {q('5.49', 'GB')}{SEP}collect {q('2.48', 'GB')}{SEP}serve {q('0.62', 'GB')}"
                   f"{SEP}postgres {q('0.27', 'GB')}", f"fixed first: census {q('1.07', 'GB')}, maintain {q('1.07', 'GB')}", True),
        ("collect share", f"needs {q('2.46', 'GB')} of {q('2.48', 'GB')}", f"sockets {n(1882)} × {q(576, 'KiB')}{SEP}message pool"
                          f"{SEP}dedupe map{SEP}work{SEP}pool floor", True),
        ("connections", f"{n(1482)} live{SEP}{n(400)} history", "every active relay has a live socket", True),
        ("socket reserve", f"room for {n(2250)} sockets", None, True),
        ("permit pool", f"{n(400)} history permits", f"at most {q(5, 'MB/s')} of history download", True),
        ("disk guards", f"inserts refused at {q(31, 'GB')} free{SEP}live stops at {q('41.3', 'GB')}{SEP}history stops at "
                        f"{q('51.7', 'GB')}", "recomputed each tick from the largest partition", True),
        ("kinds stored", f"<code>full</code> by default{SEP}encrypted <code>lean</code>{SEP}{d('20000-29999')} <code>skip</code>",
         "encrypted content is not stored", True),
        ("history start", "<code>since = \"all\"</code>: every event a relay gives", None, True),
        ("relays see", "<code>bigbrotr/0.6.0</code> <code>(+https://bigbrotr.com/operators)</code>", "the <code>User-Agent</code>; no operator contact", True)])
    return W.block("derived", "What the binary derived at start", body, aside="the same lines as <code>bigbrotr config check</code>",
                   source=CFG_ROWS, span=6)


def secrets_block():
    rows = [["<code>serve_tokens</code>", "present", f"{n(1)} token: <code>ops</code>"],
            ["<code>serve_cookie_key</code>", "present", "signs the session cookie"],
            ["<code>notify_url</code>", "present", "alerts go to it"],
            ["<code>heartbeat_url</code>", "absent", "a setup gap: no dead-man check outside the host"]]
    body = (W.table([C("Secret file", "key"), C("State", "val", r=True), C("What it does", "words")], rows, form="list")
            + W.cap("Secrets come from secret files under <code>secrets/</code>. This page never shows a secret or a URL."))
    return W.block("secrets", "Secret files", body, source=CFG_ROWS, span=6)


def roles_block(stale=False):
    def row(role, h, since, restart=False):
        mark = (f'<span class="state part w">{W.signs.state_sign("part")}restart needed</span>' if restart
                else W.lens("check_status", "ok", "current"))
        return [f"<code>{role}</code>", d(h), W.at(since), mark]
    rows = [row("collect", S.CONFIG, "2026-12-03 07:12:40Z"),
            row("census", "5e1d07c2" if stale else S.CONFIG, "2026-12-03 07:12:40Z" if not stale else "2026-11-20 09:02:11Z", stale),
            row("serve", S.CONFIG, "2026-12-03 07:12:41Z"),
            row("maintain", S.CONFIG, "2026-12-03 07:12:40Z")]
    body = W.table([C("Role", "key"), C("Loaded hash", "val"), C("Since", "time"), C("Against the file", "state", r=True)],
                   rows, size="mid")
    if stale:
        body += W.say(f"<code>census</code> runs the hash {d('5e1d07c2')}, from before the last edit of the file. It changed "
                      "<code>census.publish.enabled</code> to <code>true</code>. Restart it to load the file: "
                      "<code>docker compose restart census</code>")
    return W.block("roles", "Hash loaded by each role", body,
                   aside=f"the file: {d(S.CONFIG)}", source=CFG_ROWS)


def change_block():
    steps = [("1", ["Edit <code>bigbrotr.toml</code> on the host."]),
             ("2", ["Check it: <code>bigbrotr config check</code>. It prints every effect, the rows already stored that "
                    "change, and which roles to restart. A role never starts with a file that it refuses."]),
             ("3", ["Restart the roles it names, for example <code class='nowrap'>docker compose restart collect</code>."])]
    body = W.marks([(f'<span class="d">{k}</span>', v) for k, v in steps])
    return W.block("change", "How to change it", body,
                   aside="this page changes nothing (<a href=\"https://bigbrotr.com/docs/0.6/configuration\">configuration</a>)")


def config_body(stale=False):
    sub = ["read-only", "the configuration in force and what the binary derived from it",
           "the same as <code>bigbrotr config check</code>"]
    return (W.title("Configuration", json="/v1/config", sub=sub)
            + (W.notice("warn", "A role runs an older configuration",
                        f"<code>census</code> loaded the hash {d('5e1d07c2')}; the file is {d(S.CONFIG)}. "
                        "<a href=\"#roles\">See the roles</a>", sr="Warning") if stale else "")
            + roles_block(stale) + keys_block(stale) + W.grid(derived_block(), secrets_block()) + change_block())


# ---------------------------------------------------------------- about this instance: /v1/meta
def about_body():
    meta = facts([
        ("version", f"{d(S.VERSION)}{SEP}commit {d(S.COMMIT)}", None),
        ("schema", f"ClickHouse {d(9)}{SEP}PostgreSQL {d(6)}", None),
        ("access", "<code>public</code>", "anonymous visitors read the public pages; the operator view needs a token", True),
        ("collection", f"roles <code>collect</code>, <code>census</code>{SEP}scope <code>registry</code>",
         "every relay of the registry", True),
        ("statistics", f"complete to {W.day(S.COMPLETE_TO)}", None),
        ("request budget", f"{q('20', 'M')} rows read{SEP}{q(5, 's')} per request",
         f"<code>max_rows_to_read</code>, <code>max_time_ms</code>; a wider filter answers <code>422</code>", True)])
    prov = W.table([C("From", "time"), C("To", "time"), C("Mode", "val", r=True)],
                   [[W.day(S.STARTED), "now", "<code>all</code>"]], form="plain", dense=True,
                   caption="Which relays had each event and when is recorded for these periods.")
    levels = W.table([C("Kinds", "key"), C("Level", "val"), C("What is kept", "words")],
                     [["default", "<code>full</code>", "the whole event"],
                      ["encrypted", "<code>lean</code>", "everything but the content"],
                      [d("20000-29999"), "<code>skip</code>", "not collected: counted and dropped"]], form="plain", dense=True)
    imports = W.table([C("Source", "key"), C("Name", "val"), C("Day", "time")],
                      [[d(1), "<code>export:staging</code>", W.day("2026-03-14")]], form="plain", dense=True,
                      caption="The events of an import carry its <code>src</code>; they never count as local observations.")
    # one vocabulary in the State column: on or off; the value of /v1/meta stays in the words
    on, off = "on", "off"
    surfaces = W.table([C("Surface", "key"), C("State", "words", r=True), C("What it means here", "words", br=True)], [
        ["<code>api</code>", on, "the HTTP API at <code>/v1/</code> (<code>true</code>)"],
        ["<code>web</code>", on, "these pages (<code>true</code>)"],
        ["<code>census</code>", on, "health, checks and documents of the relays are measured (<code>full</code>)"],
        ["<code>geo</code>", off, "no country on the map: not measured by this installation (<code>false</code>)"],
        ["<code>relay</code>", off, "archive relay off (<code>false</code>)"],
        ["<code>search</code>", off, "no text index; search arrives in a later version (<code>disabled</code>)"],
        ["<code>nip66</code>", off, "NIP-66 publication off (<code>false</code>)"],
        ["<code>nip85</code>", off, "NIP-85 publication off (<code>off</code>)"],
        ["<code>rank</code>", off, "no ranking: set <code>[rank] seeds</code>, for example your own key (<code>no seeds</code>)"]],
        size="mid", dense=True)
    src = W.src(["bigbrotr.meta/1"], json="/v1/meta", pg=True)
    return (W.title("About this instance", json="/v1/meta",
                    sub=["what this installation has", "every page reads its missing words from here"])
            + W.grid(W.block("meta", "This installation", meta, source=src, span=6),
                     W.block("provenance", "Provenance", prov, source=src, span=6),
                     W.block("levels", "Storage levels per kind", levels, source=src, span=6),
                     W.block("imports", "Imports", imports, source=src, span=6))
            + W.block("surfaces", "Surfaces", surfaces, aside="on, off, or the state of a job", source=src)
            + W.block("read", "Read more", W.marks([
                ("·", [f'{W.a("/docs", "API reference")}: every resource, generated from the code of this version']),
                ("·", ['<a href="https://bigbrotr.com/docs/0.6/">Documentation</a> of version 0.6']),
                ("·", ["<code>/openapi.json</code>: the schema built into this binary"])])))


# ---------------------------------------------------------------- the token login
def login_form(invalid=None):
    """The one form that posts (web.md#access). The field is not a parameter of the API, so its label has no name."""
    inv = ' aria-invalid="true" aria-describedby="token-note"' if invalid else ""
    note = (f'<p class="field-note" id="token-note">{W.mark("err")}<span>{invalid}</span></p>' if invalid
            else '<p class="hint">Only the secret: not the name, not the quota.</p>')
    f = ('<div class="f wide"><label for="f-token">Token</label>'
         f'<input class="field" id="f-token" name="token" type="password" autocomplete="current-password"'
         f' placeholder="the secret of a line of secrets/serve_tokens"{inv}>{note}</div>')
    return W.form("/login", [f], "Log in", method="post")


def login_body(refused=False):
    note = ""
    return (W.title("Operator login")
            + note
            + W.lede("This installation runs in <code>private</code> mode: every page needs a token.")
            + login_form("This token was not accepted: it is not a token of <code>secrets/serve_tokens</code>, or it was "
                         "removed from the file. Nothing was stored." if refused else None)
            + W.grid(
                W.block("open", "The quick way", W.marks([
                    ("1", ["On the host, run <code>bigbrotr open</code>. It prints a link "
                           "<code>http://127.0.0.1:7070/login?token=…</code>."]),
                    ("2", ["Open the link once. The browser gets a session cookie and lands on the home, with the token "
                           "gone from the address bar."])]), span=6),
                W.block("cookie", "The session", facts([
                    ("lasts", q(12, "h"), "it survives a restart of <code>serve</code>", True),
                    ("ends", "at <b>log out</b>, or when the token leaves the tokens file", None, True),
                    ("holds", "the token name, the expiry and a signature; never the token", None, True)])
                    + W.cap("Scripts send <code>Authorization: Bearer …</code> instead."), span=6)))


def pages():
    anon = dict(operator=False, public=False)
    return [
        W.Page("config.html", "/config", "Configuration", config_body(), place="Config", json="/v1/config",
               cli="bigbrotr config check", state="every role runs the file in force"),
        W.Page("config-restart.html", "/config", "Configuration", config_body(stale=True), place="Config",
               json="/v1/config", cli="bigbrotr config check", state="a role runs an older hash: restart needed"),
        W.Page("about.html", "/about", "About this instance", about_body(), json="/v1/meta", operator=False, public=True,
               state="an anonymous visitor, public mode"),
        W.Page("login.html", "/login", "Operator login", login_body(), state="an anonymous visitor, private mode", **anon),
        W.Page("login-refused.html", "/login", "Operator login", login_body(refused=True), status=401,
               state="a token that is not in the tokens file", **anon),
    ]
