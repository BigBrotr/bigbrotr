"""Configuration (`/config`, operator), About this installation (`/about`) and the token login (`/login`, `/logout`)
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
IDENTITY = (S.IDENTITY_NAME, f"mailto:{S.CONTACT}")      # [identity] name, contact: identity of /v1/meta
USER_AGENT = f"bigbrotr/{S.VERSION} (+https://bigbrotr.com/operators; {IDENTITY[1]})"     # config.md#identity
KEYS = [
    ("identity.name", f"<code>\"{IDENTITY[0]}\"</code>", "bigbrotr.toml:3"),
    ("identity.contact", f"<code>\"{IDENTITY[1]}\"</code>", "bigbrotr.toml:4"),
    ("collect.relays", f"<code>\"discovered\"</code> → {n(1482)} collected relays", "bigbrotr.toml:9"),
    ("collect.networks", "<code>[\"clearnet\", \"tor\"]</code>", "bigbrotr.toml:12"),
    ("collect.since", "<code>\"all\"</code>", "default"),
    ("collect.keep", "<code>\"off\"</code>", "default"),
    ("collect.provenance", "<code>\"all\"</code>", "default"),
    ("collect.default", "<code>\"full\"</code>", "default"),
    ("collect.kinds.encrypted", "<code>\"lean\"</code> → " + ", ".join(d(k) for k in ENCRYPTED), "default"),
    ("collect.kinds.\"7\"", "<code>\"lean\"</code>", "bigbrotr.toml:21"),
    ("ephemeral kinds", f"<code>\"skip\"</code> → {d('20000-29999')}", "default"),
    ("collect.max_event_size", "<code>\"512KiB\"</code>", "default"),
    ("collect.auth", "<code>\"off\"</code>", "default"),
    ("census.geo_database", "<code>\"/geo/country.mmdb\"</code>", "bigbrotr.toml:31"),
    ("census.asn_database", "none: no network check", "default"),
    ("census.publish.enabled", "<code>false</code>", "default"),
    ("rank.seeds", '<span class="words">none: no ranking</span>', "default"),
    ("rank.publish.enabled", "<code>false</code>", "default"),
    ("serve.access", "<code>\"private\"</code>", "default"),
    ("serve.surfaces", "<code>[\"web\", \"api\"]</code>", "default"),
    ("serve.allowed_origins", "none", "default"),
    ("serve.trusted_proxies", "none", "default"),
    ("resources.memory", q(S.MEMORY_GB, "GB"), "bigbrotr.toml:43"),
    ("resources.connections", f"{n(1882)} → {n(1482)} live + {n(400)} history", "computed: active relays, bandwidth"),
    ("resources.disk_free_min", q(31, "GB"), f"computed: auto, {d('1.2')} × the largest partition ({q(26, 'GB')})"),
    ("resources.bandwidth", q(5, "MB/s"), "default"),
    ("resources.transfer_per_month", "no limit", "default"),
]


def keys_block(stale=False):
    # in the restart state the file sets census.publish.enabled; census still runs the hash from before the edit
    edited = {"census.publish.enabled": ("<code>true</code>", "bigbrotr.toml:34")} if stale else {}
    keys = list(KEYS)
    if stale:                       # publish on needs its relays (config.md#census): the edit wrote both lines
        i = next(j for j, k in enumerate(keys) if k[0] == "census.publish.enabled") + 1
        keys.insert(i, ("census.publish.relays", "<code>[\"wss://relay.damus.io\", \"wss://nos.lol\"]</code>", "bigbrotr.toml:35"))
    rows = [[f"<code>{k}</code>" if " " not in k else f'<span class="words">{k}</span>', edited.get(k, (v, o))[0],
             origin(edited.get(k, (v, o))[1])] for k, v, o in keys]      # a group of keys is words, a key is mono
    body = W.table([C("Key", "key"), C("Value", "words", br=True), C("Origin", "words")], rows, size="wide", dense=True)
    return W.block("keys", "The file in force", body, aside=f"<code>bigbrotr.toml</code>{SEP}hash {d(EDITED if stale else S.CONFIG)}",
                   source=CFG_ROWS)


def derived_block():
    body = facts([
        ("memory", f"{q(11, 'GB')} → clickhouse {q('5.32', 'GB')}{SEP}collect {q('2.40', 'GB')}{SEP}serve {q('0.60', 'GB')}"
                   f"{SEP}postgres {q('0.26', 'GB')}", f"fixed first: census {q('1.07', 'GB')}, maintain {q('1.07', 'GB')}, "
                   f"Tor proxy {q('0.27', 'GB')}", True),
        ("collect share", f"needs {q('2.26', 'GB')} of {q('2.40', 'GB')}", f"sockets {n(1882)} × {q(576, 'KiB')}{SEP}message pool {q(64, 'MiB')}"
                          f"{SEP}dedupe map {q('0.38', 'GB')} ({d('3.0')} M events a day, measured over 7 days){SEP}"
                          f"working memory {q('0.5', 'GB')}{SEP}pool floor {q('0.2', 'GB')}", True),
        ("connections", f"{n(1482)} live{SEP}{n(400)} history", "every active relay has a live socket", True),
        ("socket reserve", f"room for {n(2123)} sockets", f"{n(1882)} used: {n(1482)} live, {n(400)} history", True),
        ("byte pools", f"live {q(16, 'MB')}{SEP}history cap {q(42, 'MB')}{SEP}cold buffers {q(42, 'MB')}",
         f"fractions of the rest, {q('0.34', 'GB')}; {q('0.24', 'GB')} left for the open windows of the dedupe map", True),
        ("disk guards", f"inserts refused at {q(31, 'GB')} free{SEP}live stops at {q('41.3', 'GB')}{SEP}history stops at "
                        f"{q('51.7', 'GB')}", "recomputed each tick from the largest partition", True),
        ("kinds stored", f"<code>full</code> by default{SEP}encrypted and kind {d(7)} <code>lean</code>{SEP}{d('20000-29999')} <code>skip</code>",
         "encrypted content is not stored", True),
        ("history start", "<code>since = \"all\"</code>: every event a relay gives", None, True),
        ("relays see", f"<code>{W.esc(USER_AGENT)}</code>", "the <code>User-Agent</code>, with the contact of <code>[identity]</code>", True)])
    return W.block("derived", "What the binary derived at start", body, aside="the same lines as <code>bigbrotr config check</code>",
                   source=CFG_ROWS, span=6)


def secrets_block():
    rows = [["<code>serve_tokens</code>", "set", f"{n(1)} token: <code>ops</code>"],
            ["<code>serve_cookie_key</code>", "set", "signs the session cookie"],
            ["<code>identity_key</code>", "set", "the name of this installation: signs NIP-66 when publishing is on"],
            ["<code>notify_url</code>", "set", "alerts go to it"],
            ["<code>heartbeat_url</code>", "not set", "a setup gap: no dead-man check outside the host"]]
    body = (W.table([C("Secret file", "key"), C("State", "val", r=True), C("What it does", "words")], rows, form="list")
            + W.cap("Secrets come from secret files under <code>secrets/</code>. This page never shows a secret or a URL."))
    return W.block("secrets", "Secret files", body, source=CFG_ROWS, span=6)


EDITED = "9b62e0f4"            # the file after the edit of census.publish (config-restart); census still runs S.CONFIG


def roles_block(stale=False):
    def row(role, h, since, restart=False):
        mark = (f'<span class="state part w">{W.signs.state_sign("part")}restart needed</span>' if restart
                else W.lens("check_status", "ok", "current", True))
        return [f"<code>{role}</code>", d(h), W.at(since), mark]
    f = EDITED if stale else S.CONFIG
    rows = [row("collect", f, "2026-12-09 09:20:12Z" if stale else "2026-12-03 07:12:40Z"),
            row("census", S.CONFIG, "2026-12-03 07:12:40Z", stale),
            row("serve", f, "2026-12-09 09:20:13Z" if stale else "2026-12-03 07:12:41Z"),
            row("maintain", f, "2026-12-09 09:20:12Z" if stale else "2026-12-03 07:12:40Z")]
    body = W.table([C("Role", "key"), C("Loaded hash", "val"), C("Since", "time"), C("Against the file", "state", r=True)],
                   rows, size="mid")
    if stale:
        body += W.say(f"<code>census</code> runs the hash {d(S.CONFIG)}, from before the last edit of the file.")
    return W.block("roles", "Hash loaded by each role", body,
                   aside=f"the file: {d(EDITED if stale else S.CONFIG)}", source=CFG_ROWS)


def change_block():
    """The steps after a change of config.md#reload, the same on every surface."""
    steps = [("1", ["Edit <code>bigbrotr.toml</code> on the host."]),
             ("2", ["Check it: <code>bigbrotr config check</code>. It prints every effect, the rows already stored that "
                    "change, and which roles to restart. A role never starts with a file that it refuses."]),
             ("3", ["When it says that the generated files are stale: <code class='nowrap'>bigbrotr config env</code>, "
                    "then <code class='nowrap'>docker compose up -d</code>, which recreates the services whose Compose "
                    "definition changed."]),
             ("4", ["Restart each role it names that <code>up -d</code> did not recreate, for example "
                    "<code class='nowrap'>docker compose restart census</code>. A changed file alone needs the restart."])]
    body = W.marks([(f'<span class="d">{k}</span>', v) for k, v in steps])
    return W.block("change", "How to change it", body,
                   aside="this page changes nothing (<a href=\"https://bigbrotr.com/docs/0.6/configuration\">configuration</a>)")


def config_body(stale=False):
    sub = ["read-only", "the configuration in force and what the binary derived from it",
           "the same as <code>bigbrotr config check</code>"]
    return (W.title("Configuration", json="/v1/config", sub=sub)
            + (W.notice("warn", "A role runs an older configuration",
                        f"<code>census</code> loaded the hash {d(S.CONFIG)}; the file is {d(EDITED)}. "
                        "The edit set <code>census.publish.enabled</code> to <code>true</code>, which needs the secret "
                        "<code>identity_key</code>, so the generated files are stale too. "
                        "<a class=\"nowrap\" href=\"#roles\">See the roles</a>", ways=["bigbrotr config check", "bigbrotr config env",
                                                                                    "docker compose up -d", "docker compose restart census"],
                        sr="Warning") if stale else "")
            + roles_block(stale) + keys_block(stale) + W.grid(derived_block(), secrets_block()) + change_block())


# ---------------------------------------------------------------- about this installation: /v1/meta
def about_body():
    meta = facts([
        ("version", f"{d(S.VERSION)}{SEP}commit {d(S.COMMIT)}", None),
        ("operator", f"<code>[identity] name</code> {W.esc(IDENTITY[0])}{SEP}<code>contact</code> "
                     f'<a href="{IDENTITY[1]}"><code>{IDENTITY[1]}</code></a>',
         "the same contact that the <code>User-Agent</code> sends to relays", True),
        ("schema", f"ClickHouse {d(9)}{SEP}PostgreSQL {d(6)}", None),
        ("access", "<code>private</code>", "every page and resource needs a token, but the login page", True),
        ("collection", f"roles <code>collect</code>, <code>census</code>{SEP}scope <code>registry</code>",
         "every relay of the registry", True),
        ("statistics", f"complete to {W.day(S.COMPLETE_TO)}", None),
        ("request budget", f"{q('200', 'M')} rows read{SEP}{q(10, 's')} per request, with a token",
         f"<code>max_rows_to_read</code>, <code>max_time_ms</code>; a wider filter answers <code>422</code>", True)])
    prov = W.table([C("From", "time"), C("To", "time"), C("Mode", "val", r=True)],
                   [[W.day(S.STARTED), W.day("2026-01-31"), "<code>all</code>"],
                    W.hatch_row(f"{W.day('2026-02-01')} to {W.day('2026-03-31')}: <code>off</code>, not recorded"),
                    [W.day("2026-04-01"), "now", "<code>all</code>"]], form="plain", dense=True,
                   caption="Which relays had each event and when is recorded for these periods.")
    levels = W.table([C("Kinds", "key"), C("Level", "val"), C("What is kept", "words")],
                     [["default", "<code>full</code>", "the whole event"],
                      ["encrypted", "<code>lean</code>", "everything but the content"],
                      [d(7), "<code>lean</code>", "everything but the content"],
                      [d("20000-29999"), "<code>skip</code>", "not collected: counted and dropped"]], form="plain", dense=True)
    imports = W.table([C("Source", "key"), C("Name", "val"), C("Day", "time")],
                      [[d(1), "<code>export:staging</code>", W.day("2026-03-14")]], form="plain", dense=True,
                      caption="The events of an import carry its <code>src</code>; they never count as local sightings.")
    # one vocabulary in the State column: on or off; the value of /v1/meta stays in the words
    on, off = "on", "off"
    surfaces = W.table([C("Surface", "key"), C("State", "words", r=True), C("What it means here", "words", br=True)], [
        ["<code>api</code>", on, "the HTTP API at <code>/v1/</code> (<code>true</code>)"],
        ["<code>web</code>", on, "these pages (<code>true</code>)"],
        ["<code>census</code>", on, "health, checks and documents of the relays are measured (<code>full</code>)"],
        ["<code>geo</code>", on, "the country of each address, from <code>[census] geo_database</code> (<code>true</code>)"],
        ["<code>relay</code>", off, "archive relay off (<code>false</code>)"],
        ["<code>search</code>", off, "no text index; search arrives in a later version (<code>disabled</code>)"],
        ["<code>nip66</code>", off, "NIP-66 publication off (<code>false</code>)"],
        ["<code>nip85</code>", off, "NIP-85 publication off (<code>off</code>)"],
        ["<code>rank</code>", off, "no ranking: set <code>[rank] seeds</code>, for example your own key (<code>no seeds</code>)"]],
        size="mid", dense=True)
    src = W.src(["bigbrotr.meta/1"], json="/v1/meta", pg=True)
    return (W.title("About this installation", json="/v1/meta",
                    sub=["what this installation has", "every page reads its missing words from here"])
            + W.lede("BigBrotr discovers, monitors and archives the Nostr network, with provenance, on the machine of "
                     "whoever installs it. This installation collects public events from relays, checks the "
                     "relays, and shows what it saw; what it did not ask a relay is “unknown”, never “zero”.")
            + W.grid(W.block("meta", "This installation", meta, source=src, span=6),
                     W.block("provenance", "Provenance", prov, source=src, span=6),
                     W.block("levels", "Storage levels per kind", levels, source=src, span=6),
                     W.block("imports", "Imports", imports, source=src, span=6))
            + W.block("surfaces", "Surfaces", surfaces, aside="on, off, or the state of a job", source=src)
            + W.block("read", "Read more", W.marks([
                ("·", [f'{W.a("/docs", "API reference")}: every resource, generated from the code of this version']),
                ("·", ['<a href="https://bigbrotr.com/docs/0.6/">Documentation</a> of version 0.6']),
                ("·", ['<a href="/openapi.json"><code>/openapi.json</code></a>: the schema built into this binary'])])))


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
            + (W.cap(f"HTTP {d(401)} <code>token-required</code>") if refused else "")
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
        W.Page("about.html", "/about", "About this installation", about_body(), place="About", json="/v1/meta",
               state="a token holder: the meta document of this installation"),
        W.Page("login.html", "/login", "Operator login", login_body(), state="an anonymous visitor, private mode", **anon),
        W.Page("login-refused.html", "/login", "Operator login", login_body(refused=True), status=401,
               state="a token that is not in the tokens file", **anon),
    ]
