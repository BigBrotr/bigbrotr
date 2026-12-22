"""Configuration (`/config`, operator), About this installation (`/about`) and the token login (`/login`, `/logout`)
(web.md#config, #about, #access; api.md#res-status, #res-meta, #access, #budget).

The configuration page holds one block for the operator who opens the installation to others, "What an anonymous
reader can open". About is the fixed place for what the other pages do not repeat: who runs the installation, from
where it reads, how a number is counted, what a relay operator can do; it is a place of the bar, and the context
line of every public page links it.

Files: config.html (a private installation, the default), config-public.html (`[serve] access = "public"`),
config-restart.html (a role runs an older hash), about.html (an anonymous reader, public mode), login.html,
login-refused.html.
"""
import sample as S
import web as W
from web import C, SEP, a, d, n, q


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


def keys_block(stale=False, public=False):
    # in the restart state the file sets census.publish.enabled; census still runs the hash from before the edit
    edited = {"census.publish.enabled": ("<code>true</code>", "bigbrotr.toml:34")} if stale else {}
    if public:                      # one key opens the installation to anonymous readers: the file has its own hash
        edited["serve.access"] = ("<code>\"public\"</code>", "bigbrotr.toml:38")
        edited["census.asn_database"] = ("<code>\"/geo/asn.mmdb\"</code>", "bigbrotr.toml:32")     # /about names the AS
    keys = list(KEYS)
    if public:                      # /about says that the write probe is on
        i = next(j for j, k in enumerate(keys) if k[0] == "census.geo_database")
        keys.insert(i, ("census.write_probe", "<code>true</code>", "bigbrotr.toml:30"))
    if stale:                       # publish on needs its relays (config.md#census): the edit wrote both lines
        i = next(j for j, k in enumerate(keys) if k[0] == "census.publish.enabled") + 1
        keys.insert(i, ("census.publish.relays", "<code>[\"wss://relay.damus.io\", \"wss://nos.lol\"]</code>", "bigbrotr.toml:35"))
    rows = [[f"<code>{k}</code>" if " " not in k else f'<span class="words">{k}</span>', edited.get(k, (v, o))[0],
             origin(edited.get(k, (v, o))[1])] for k, v, o in keys]      # a group of keys is words, a key is mono
    body = W.table([C("Key", "key"), C("Value", "words", br=True), C("Origin", "words")], rows, size="wide", dense=True)
    return W.block("keys", "The file in force", body,
                   aside=f"<code>bigbrotr.toml</code>{SEP}hash {d(EDITED if stale else S.CONFIG_PUBLIC if public else S.CONFIG)}",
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
        ("relays see", f'<code class="ua">{W.esc(USER_AGENT)}</code>', "the <code>User-Agent</code>, with the contact of <code>[identity]</code>", True)])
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


def roles_block(stale=False, public=False):
    def row(role, h, since, restart=False):
        mark = (f'<span class="state part w">{W.signs.state_sign("part")}restart needed</span>' if restart
                else W.lens("check_status", "ok", "current", True))
        return [f"<code>{role}</code>", d(h), W.at(since), mark]
    f = EDITED if stale else S.CONFIG_PUBLIC if public else S.CONFIG
    rows = [row("collect", f, "2026-12-09 09:20:12Z" if stale else "2026-12-03 07:12:40Z"),
            row("census", S.CONFIG_PUBLIC if public else S.CONFIG, "2026-12-03 07:12:40Z", stale),
            row("serve", f, "2026-12-09 09:20:13Z" if stale else "2026-12-03 07:12:41Z"),
            row("maintain", f, "2026-12-09 09:20:12Z" if stale else "2026-12-03 07:12:40Z")]
    body = W.table([C("Role", "key"), C("Loaded hash", "val"), C("Since", "time"), C("Against the file", "state", r=True)],
                   rows, size="mid")
    if stale:
        body += W.say(f"<code>census</code> runs the hash {d(S.CONFIG)}, from before the last edit of the file.")
    return W.block("roles", "Hash loaded by each role", body,
                   aside=f"the file: {d(f)}", source=CFG_ROWS)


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


PUBLIC_PAGES = ("the home, the relay list and each relay page, the comparison of relays, an event and the event list, an author, "
                "the kinds, coverage, the statistics, the relays by country and network, About; the ranking from v0.10")


def anon_block(public=False):
    """What an anonymous reader can open (web.md#config): the access mode, the public pages and resources, the budget
    of one anonymous request and the quota per address, the relay interface, the contact. An operator reads it before
    the installation is opened: in private mode the block says "Nothing", then what `access = "public"` would open."""
    rows = [
        ("pages", PUBLIC_PAGES, "never: status and configuration"),
        ("resources", "<code>/v1/meta</code>, <code>/v1/events</code>, <code>/v1/events/count</code>, <code>/v1/relays</code>, "
                      "<code>/v1/coverage</code>, <code>/v1/authors</code>, <code>/v1/stats</code>; <code>/v1/rank</code> from v0.10",
         "never: <code>/v1/status</code>, <code>/v1/config</code>, <code>/metrics</code>, SQL, a token or another credential"),
        ("the record", "as it is stored: every kind at its level, and an event that its author asked to delete or to vanish, or "
                       "that expired, with its mark",
         f"a kind at level <code>lean</code> has no content for any reader: the encrypted kinds, and kind {d(7)}"),
        ("one request", f"at most {q(20, 'M')} rows read{SEP}{q(5, 's')}{SEP}{q(1, 'GB')} of memory",
         f"{n(8)} anonymous queries at once; a wider question answers <code>422</code>, a full queue <code>503 busy</code>"),
        ("one address", f"{q(200, 'M')} rows read a minute{SEP}{n(4)} requests at once",
         "an IPv4 address or an IPv6 /64. A page is one request; the rows of its reads count against the quota. Above "
         "it: <code>429 rate-limited</code>"),
        ("all anonymous readers", f"{q(2, 'billion')} rows read a minute, together", "so that many addresses cannot take more than this share"),
        ("relay interface", "<code>off</code>", "<code>[serve] surfaces</code> has no <code>relay</code>: no Nostr client can read this installation"),
        ("contact", f'<a href="{IDENTITY[1]}"><code>{IDENTITY[1]}</code></a>',
         f'set: About, each relay page and the <code>User-Agent</code> show it ({a("/about", "About")})'),
    ]
    if public:
        body = (facts([("access mode", "<code>public</code>", "<code>[serve] access</code>: a reader with no token opens what is below; "
                        "the operator view needs a token")] + rows, cls="anon")
                + W.cap("The budgets and the quotas are start values of this release; a token has its own quota in "
                        "<code>secrets/serve_tokens</code>."))
    else:
        body = (W.say("<b>Nothing.</b> Every page needs a token.").replace('class="say"', 'class="say big"')
                + facts([("access mode", "<code>private</code>", "the default: a request with no token gets <code>401 "
                          "token-required</code> on every page and resource"),
                         ("answer without a token", "<code>/login</code>, <code>/healthz</code>, <code>/robots.txt</code>, the "
                          "stylesheet, the font files and the icon", "they hold nothing of the record")], cls="anon")
                + f"<h3 class=\"minor\">What <code>[serve] access = \"public\"</code> would open</h3>"
                + facts(rows, cls="anon")
                + W.cap("To open the installation: set the key, then the steps of “How to change it” below. The budgets "
                        "and the quotas are start values of this release."))
    return W.block("anonymous", "What an anonymous reader can open", body,
                   aside="<code>public</code> mode" if public else "<code>private</code> mode", source=CFG_ROWS)


def config_body(stale=False, public=False):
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
            + roles_block(stale, public) + anon_block(public) + keys_block(stale, public)
            + W.grid(derived_block(), secrets_block()) + change_block())


# ---------------------------------------------------------------- about this installation: /v1/meta
VANTAGE = f"AS {d(24940)}, area {d('u0')}, IPv4 and IPv6"       # `vantage` of /v1/meta: where a network time was measured from
CITE_EXAMPLE = (f"bigbrotr {W.VERSION_MARK} · events period=month 2026-11 · "
                + S.CITE_CUT.replace("config 3c1f9a02e7d4", "config 8d07e5b1c2a9")
                + " · bigbrotr stats events --period month --since 2026-11 --until 2026-11 --as-of 2026-12-08")
ABOUT_SRC = W.src(["bigbrotr.meta/1"], json="/v1/meta", pg=True)


def about_who():
    """1. Who and from where: the identity, the installation, the vantage, the access mode."""
    body = facts([
        ("operator", f'<span class="d">{W.esc(IDENTITY[0])}</span>', "<code>[identity] name</code>, as the operator wrote it"),
        ("contact", f'<a href="{IDENTITY[1]}"><code>{S.CONTACT}</code></a>',
         "the same contact that the <code>User-Agent</code> sends to relays"),
        ("installation", f"one BigBrotr installation{SEP}version {d(W.VERSION_MARK)}{SEP}commit {d(S.COMMIT)}",
         f"schema: ClickHouse {d(9)}, PostgreSQL {d(6)}"),
        # fields provisional: `vantage` of /v1/meta, under the rule of [census.publish] vantage; with that key empty
        # the row is not printed
        ("reads from", W.provisional("vantage of /v1/meta") + VANTAGE,
         "every network time on these pages was measured from here; another place sees other times"),
        ("access mode", "<code>public</code>", f'an anonymous reader opens the public pages; the operator view needs a token '
                                               f'({a("/login", "operator login")})')])
    return W.block("who", "Who and from where", body, source=ABOUT_SRC, span=6)


def about_numbers():
    """2. How to read a number here: words only, about 120 words."""
    body = ('<div class="prose-b">'
            "<p>Every number on these pages is what this installation saw on the relays it collects from. It is not a "
            "number of the whole network.</p>"
            "<p><b>seen</b>: counted from what a relay sent here. A relay that removes an event later does not lower it.</p>"
            "<p><b>covered</b>: a closed history session of a relay covers a span of time. A number of a month names "
            "how many relays covered that month.</p>"
            "<p><b>absent</b>: a relay was asked for the time of an event and did not return it. It always stands with "
            "its proof.</p>"
            "<p><b>unknown</b>: no proof either way. It is never zero.</p>"
            "<p>A count of a month can still grow: history is read after it was written. Another installation collects "
            "from other relays, from another place, and sees other numbers.</p>"
            f'<p>What was asked of each relay, and what was not: {a("/coverage", "Coverage")}. How one statistic is counted: '
            f'“How it is counted” on its page ({a("/stats", "Statistics")}).</p></div>')
    return W.block("numbers", "How to read a number here", body, span=6)


def about_collects():
    """3. What it collects: the scope of relays, the storage levels per kind, the provenance periods, the imports."""
    scope = facts([
        ("relays", f"{n(S.COLLECTED)} collected on {n(S.ADDRESSES)} addresses and {n(S.ADDRESSES_CDN)} CDN addresses",
         f'scope <code>registry</code>: every active relay of the registry ({a("/relays", "Relays")})'),
        ("known", f"{n(S.KNOWN)} on {n(S.KNOWN_ADDRESSES)} addresses and {n(S.KNOWN_ADDRESSES_CDN)} CDN addresses",
         "every relay of the registry, collected or not"),
        ("networks", "<code>clearnet</code>, <code>tor</code>", None),
        ("roles", "<code>collect</code>, <code>census</code>", "it collects events and it checks relays"),
        ("history", "<code>since = \"all\"</code>", "every event that a relay gives")])
    levels = W.table([C("Kinds", "key"), C("Level", "val"), C("What is kept", "words")],
                     [["default", "<code>full</code>", "the whole event"],
                      ["encrypted", "<code>lean</code>", "kept without content: the ciphertext is not stored"],
                      [d(7), "<code>lean</code>", "kept without content"],
                      [d("20000-29999"), "<code>skip</code>", "not kept: not collected"]], form="plain", dense=True)
    prov = W.table([C("From", "time"), C("To", "time"), C("Mode", "val", r=True)],
                   [[W.day(S.STARTED), W.day("2026-01-31"), "<code>all</code>"],
                    W.hatch_row(f"{W.day('2026-02-01')} to {W.day('2026-03-31')}: <code>off</code>, not recorded"),
                    [W.day("2026-04-01"), "now", "<code>all</code>"]], form="plain", dense=True,
                   caption="Which relays had each event and when is recorded for these periods.")
    imports = W.table([C("Import", "key"), C("Source", "val"), C("Day", "time")],
                      [[d(1), "<code>export:staging</code>", W.day("2026-03-14")]], form="plain", dense=True,
                      caption="The sightings of an import carry its <code>import_id</code>; they never count as "
                              "sightings of this installation.")
    return W.group("collects", "What it collects", None,
                   W.block("scope", "Relays", scope, source=ABOUT_SRC, span=6, h=3),
                   W.block("levels", "Storage levels per kind", levels, source=ABOUT_SRC, span=6, h=3),
                   W.block("provenance", "Provenance", prov, source=ABOUT_SRC, span=6, h=3),
                   W.block("imports", "Imports", imports, source=ABOUT_SRC, span=6, h=3))


def about_operators():
    """4. For relay operators: the User-Agent, what is asked and how often, how to limit or block, the contact."""
    body = facts([
        ("it says", f'<code class="ua">{W.esc(USER_AGENT)}</code>', "the <code>User-Agent</code> of every connection and request"),
        ("it reads", "one live subscription per relay; the past by NIP-77 or by paged REQ, one request per host at a time",
         "a governor slows history, never a relay's answer"),
        ("it checks", f"<code>open</code> and <code>read</code> every {q(30, 'min')} on a fresh connection; the NIP-11 "
                      f"document every {q(1, 'h')}; DNS and the certificate every {q(6, 'h')}", "the write probe is on here: one small event of its own key every 6 h, read back once to see that the relay kept it"),
        ("to limit it", "answer HTTP 429, 503 with <code>Retry-After</code>, or <code>CLOSED rate-limited:</code>",
         f"the host is paused, from {q(60, 's')} up to {q(6, 'h')}; the relay page then says “paused (rate limit)”"),
        ("to block it", "refuse the <code>User-Agent</code> or the address (HTTP 403)",
         f"after {q(7, 'days')} it reads “refuses this installation” and gets one connection a day"),
        ("contact", f'<a href="{IDENTITY[1]}"><code>{S.CONTACT}</code></a>', "the operator of this installation"),
        ("more", '<a href="https://bigbrotr.com/operators">bigbrotr.com/operators</a>',
         f'how this installation sees one relay: its page, “For the operator of this relay” ({a("/relays", "Relays")})')])
    return W.block("operators", "For relay operators", body, source=ABOUT_SRC, span=6)


def about_cite():
    """5. How to cite and reuse: the cite line, the API reference, the SQL views, the export, the licence."""
    body = facts([
        ("cite", f'<code class="citeline">{W.unbroken(W.esc(CITE_EXAMPLE))}</code>',
         f'each statistic prints its line in “Use these numbers”: it names the cut, so the same number can be read again '
         f'({a("/stats", "Statistics")})'),
        ("API", f'{a("/docs", "API reference")}{SEP}<a href="/openapi.json"><code>/openapi.json</code></a>',
         "every page has its JSON twin under <code>/v1/</code>; the address is in its footer"),
        ("SQL", "the <code>bb.*</code> views", "the query of each block is in its source line; the views are open to the "
                                               "operator of an installation, never to an anonymous reader"),
        ("export", "<code>bigbrotr export --public</code>", "Parquet or JSONL with a manifest: ask the operator of this installation"),
        ("licence", "no licence stated for the observations", "events belong to their authors; the software is "
                                                              "<code>MIT OR Apache-2.0</code>")])
    return W.block("cite", "How to cite and reuse", body, source=ABOUT_SRC, span=6)


def about_surfaces():
    """6. Surfaces and state: one vocabulary in the State column, on or off; the value of /v1/meta stays in the words."""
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
        ["<code>rank</code>", off, "no ranking (<code>no seeds</code>)"]],
        size="mid", dense=True)
    state = facts([
        ("statistics", f"complete to {W.day(S.COMPLETE_TO)}", "the last insert day that the statistics job finished"),
        ("text index", "<code>disabled</code>", "search arrives in a later version"),
        ("request budget", f"{q(20, 'M')} rows read{SEP}{q(5, 's')} per request", "for an anonymous reader: "
         "<code>max_rows_to_read</code>, <code>max_time_ms</code>; a wider filter answers <code>422</code>")])
    return W.group("surfaces", "Surfaces and state", None,
                   W.block("surface-list", "Surfaces", surfaces, aside="on or off", source=ABOUT_SRC, span=7, h=3),
                   W.block("state", "State", state, source=ABOUT_SRC, span=5, h=3))


def about_body():
    nav = ('<nav class="partnav" aria-label="The parts of this page">'
           + "".join(f'<a href="#{i}">{w}</a>' for i, w in (("who", "Who and from where"), ("numbers", "How to read a number"),
                                                           ("collects", "What it collects"), ("operators", "For relay operators"),
                                                           ("cite", "How to cite and reuse"), ("surfaces", "Surfaces and state")))
           + "</nav>")
    return (W.title("About this installation", json="/v1/meta")
            + W.lede("BigBrotr discovers, monitors and archives the Nostr network, with provenance, on the machine of "
                     "whoever installs it. This page says who runs this installation, from where it reads, how a number "
                     "is counted here, and what a relay operator can do.")
            + W.inline([f'<span class="d">{W.esc(IDENTITY[0])}</span>', "one BigBrotr installation", f"version {d(W.VERSION_MARK)}"], "sub")
            + nav
            + W.grid(about_who(), about_numbers())
            + about_collects()
            + W.grid(about_operators(), about_cite())
            + about_surfaces())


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
               cli="bigbrotr config check", state="a private installation (the default): every role runs the file in force"),
        W.Page("config-public.html", "/config", "Configuration", config_body(public=True), place="Config", json="/v1/config",
               cli="bigbrotr config check", public=True,
               state="a public installation: what an anonymous reader can open"),
        W.Page("config-restart.html", "/config", "Configuration", config_body(stale=True), place="Config",
               json="/v1/config", cli="bigbrotr config check", state="a role runs an older hash: restart needed"),
        W.Page("about.html", "/about", "About this installation", about_body(), place="About", json="/v1/meta",
               operator=False, public=True,
               description=(f"{S.IDENTITY_NAME}: one BigBrotr installation, version {S.VERSION}. Who runs it, from where it "
                            "reads, how a number is counted here, what a relay operator can do."),
               state="an anonymous reader, public mode: who runs it, how to read a number, for relay operators"),
        W.Page("login.html", "/login", "Operator login", login_body(), state="an anonymous reader, private mode", **anon),
        W.Page("login-refused.html", "/login", "Operator login", login_body(refused=True), status=401,
               state="a token that is not in the tokens file", **anon),
    ]
