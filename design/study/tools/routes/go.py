"""The target of the universal box (`/go?q=`): the resolver of the core decides the target and `serve` answers
`303` to it (web.md#home). These are the answers that are a page, not a redirect.

Files: go-choice.html (64 hex that are an event id and a pubkey), go-not-found.html (64 hex that are neither),
go-relay-unknown.html (a relay URL that is not in the registry), go-secret.html (a secret key), go-forms.html
(any other input, before search arrives in v0.9), go-nip05.html (a NIP-05 name: never resolved).
"""
import hashlib

import sample as S
import signs
import web as W
from routes import event as EV
from routes import errors as ER
from routes.event import npub1
from web import C, SEP, d, n, q

HEX = "8e2d41c07a95f3b6d10e4c8a2f7b9e35c61d0a84f2e7b93c5d18a6f04e92b7c3"   # an id that is an event and a key
MISS = "1b11c0a9e47f2d38b5a6c19e0d74f3a28c5e9b1d06f47a2e3c8b9d0f1a2bde15"


def meta(status, typ=None):
    """The meta line of an answer that is not a redirect: its HTTP status and, for a problem, its type."""
    return [f"HTTP {d(status)}"] + ([f"type <code>{typ}</code>"] if typ else ["a page, not a redirect"])


def head(value, sub=None, words="Open an event, an author, a relay or a kind"):
    """The title and the box again, with the input in it: the person fixes it and tries again. A 64-hex input does
    not fit the box on a phone: it stands in full under it, in two lines of 32."""
    whole = (f'<p class="hint">You gave:<br><span class="d">{W.ident(value)}</span></p>'
             if len(value) == 64 and all(c in "0123456789abcdef" for c in value) else "")
    return W.title(words, sub=sub) + W.ubox(value) + whole


def log_line():
    return W.cap("The request log holds the route, never what was typed into the box.")


OTHER_NPUB = npub1(hashlib.sha256(b"go-choice author").hexdigest())


def choice_body():
    ev = W.block("as-event", "An event with this id", W.facts([
        ("kind", f"{d(1)} <span class=\"unit\">text note</span>", None),
        ("created_at", W.at("2026-11-17 08:22:47Z"), None),
        ("author", W.a(f"/authors/{OTHER_NPUB}", f'<span class="d">{OTHER_NPUB[:17]}…{OTHER_NPUB[-7:]}</span>')
         + " <span class=\"muted\">no profile stored</span>", None, True)])
        + W.more(W.a(f"/events/{HEX}", "Open the event")),
        source=W.src(["bb.event_by_id"], json=f"/v1/events/{HEX}",
                     sql=f"SELECT id, kind, created_at, pubkey\nFROM bb.event_by_id(id = '{HEX}');"), span=6)
    au = W.block("as-author", "An author with this pubkey", W.facts([
        ("events stored", n(212), None),
        ("last event", W.at("2026-12-07 21:40:02Z"), None),
        ("profile name", "none stored", None, True)])
        + W.more(W.a(f"/authors/{HEX}", "Open the author")),
        source=W.src(["bb.events_of"], json=f"/v1/authors/{HEX}",
                     sql=f"SELECT count() AS events, max(created_at) AS last\nFROM bb.events_of(author = '{HEX}', kinds = []);"), span=6)
    return (head(HEX, meta(200))
            + W.lede(f"These {d(64)} hex characters are two things here: the id of a stored event, and the public key "
                     "of an author with stored events. Choose one.")
            + W.grid(ev, au) + log_line())


def not_found_body():
    checked = W.marks([
        (W.mark("ok", "checked"), [f"Valid: {d(64)} lower-case hex characters."]),
        (signs.use("lens-ring", "lens") + '<span class="sr">looked, nothing there</span>', [f"Not an event id in the id index, which is complete to {W.at('2026-12-09 10:42:15Z')}."]),
        (signs.use("lens-ring", "lens") + '<span class="sr">looked, nothing there</span>', ["Not the public key of an author with a stored event."])])
    why = W.marks([
        ("·", [f"No collected relay served it. This installation collects from {n(S.COLLECTED)} relays: an event that none of "
                 "them served is not here."]),
        ("·", [f"Its kind is not collected here, for example {d('20000-29999')} (level <code>skip</code>)."]),
        ("·", ["It is a secret key or a hash of something else: then it never was an event or an author."])])
    return (head(MISS, meta(404, "not-found"), words="Not found here")
            + W.notice("note", EV.nothing("No event or author with this id"),
                       "This installation holds no event with this id and no event by this public key. That does not mean "
                       "that it does not exist: it holds only what its relays gave it.")
            + W.grid(W.block("checked", "What was checked", checked,
                             source=W.src(["bb.event_by_id", "bb.events_of"], json=f"/v1/events/{MISS}",
                                          sql=f"SELECT id FROM bb.event_by_id(id = '{MISS}');\n"
                                              f"SELECT count() AS events\nFROM bb.events_of(author = '{MISS}', kinds = []);"), span=6),
                     W.block("why", "Why it can be missing", why, span=6))
            + ER.problem({"type": "/docs/problems#not-found", "title": "Not found here: no event or author with this id", "status": 404,
                          "detail": "no event with this id and no event by this public key", "fix": []},
                         "01JEZ7C4M2N8P0R5S7T9V1W3XA")
            + log_line())


def relay_unknown_body():
    typed = "WSS://Relay.Example.COM:443/nostr/"
    canon = "wss://relay.example.com/nostr"
    rows = [["R2", "scheme and host in lower case", "<code>WSS://Relay.Example.COM</code> → <code>wss://relay.example.com</code>"],
            ["R6", "default port removed", "<code>:443</code>"], ["R7", "trailing slash removed", "<code>/nostr/</code> → <code>/nostr</code>"],
            ["R9", "network from the host", "<code>clearnet</code>"]]
    body = W.table([C("Rule", "key"), C("What it does", "words"), C("Here", "words")], rows, size="mid", dense=True)
    return (head(typed, meta(404, "not-found"), words="Not known here")
            + W.notice("note", EV.nothing("No relay with this address in the registry"),
                       f"The canonical form of this address is <code>{canon}</code>. No relay of the registry has it, as a "
                       "relay or as an alias, so this installation has no data about it.")
            + W.block("rules", "The URL rules that applied", body, aside="URL rules v1",
                      source=W.src(["PostgreSQL: relay registry"], json=f"/v1/relays/wss/relay.example.com/nostr", pg=True))
            + W.block("next", "Ways forward", W.marks([
                ("·", ['Check the address: the same host as <span class="url"><span>wss://</span><span class="h">relay.example.com</span></span> '
                       "is not known either."]),
                ("·", ["To collect this relay, the operator of this installation adds it on the host. This page changes nothing."])])
                + f'<p class="ways">On the host:<code>bigbrotr relay add {canon}</code></p>')
            + ER.problem({"type": "/docs/problems#not-found", "title": "Not known here: no relay with this address in the registry", "status": 404,
                          "detail": f"no relay or alias {canon}", "fix": [f"bigbrotr relay add {canon}"]},
                         "01JEZ7C6Q4S0T2V4W6X8Y0Z2BC")
            + log_line())


def secret_body():
    return (W.title("Refused: a secret key", sub=meta(400, "invalid-filter")) + W.ubox()
            + W.notice("err", "This looks like a secret key: never paste it anywhere",
                       "Anyone who has it can sign as you. It was not stored and not logged, and this page does not show it "
                       "back. If you pasted it into other places too, move to a new key.", sr="Refused")
            + W.block("instead", "What the box takes instead", W.marks([
                ("·", ["<code>npub1…</code> or <code>nprofile1…</code>: the public form of a key, for its author page."]),
                ("·", [f"An event id: {d(64)} hex characters, <code>note1…</code> or <code>nevent1…</code>."]),
                ("·", ["A relay, a kind or a hashtag: <code>relay.example.org</code>, <code>kind 1</code>, <code>#nostr</code>."])]))
            + ER.problem({"type": "/docs/problems#invalid-filter", "title": "This looks like a secret key", "status": 400,
                          "detail": "nsec1 is refused; the value was not stored and is not shown",
                          "errors": [{"field": "q", "reason": "secret-key"}], "fix": []}, "01JEZ7C8S6T2V4X6Y8Z0A2C4DE")
            + log_line())


FORMS = [("64 hex characters", "an event id or a public key", "the event, the author, or a choice of both"),
         ("<code>note1…</code>, <code>nevent1…</code>", "an event", "the event page; the relay hints are not used"),
         ("<code>naddr1…</code>, <code>kind:pubkey:d</code>", "a coordinate", "the current version of the coordinate"),
         ("<code>npub1…</code>, <code>nprofile1…</code>", "a public key", "the author page; the relay hints are not used"),
         ("<code>wss://…</code>, <code>ws://…</code>, a host name", "a relay", "the relay page; <code>wss://</code> for a bare host"),
         ("<code>kind 1</code>, <code>kind:1</code>, a whole number from 0 to 65535", "a kind", "the kind page"),
         ("<code>#nostr</code>", "a hashtag", "the event list with the tag filter"),
         ("<code>name@example.org</code>", "a NIP-05 name", "nothing: a NIP-05 name is not resolved. Paste the npub")]


def forms_body():
    rows = [[f, w, t] for f, w, t in FORMS]
    tbl = W.table([C("Form", "words"), C("What it is", "words"), C("Opens", "words", br=True)], rows, size="mid")
    return (head("relay damus", meta(200))
            + W.lede("<b>Not a form this box knows.</b> It opens one thing by its identifier. Text search arrives in a "
                     "later version.")
            + W.block("forms", "The forms it takes", tbl,
                      aside=f"<code>nsec1…</code> is refused, never stored")
            + log_line())


def nip05_body():
    """A NIP-05 name: never resolved. A lookup would be a request to a host that a stranger chose."""
    rows = [[f, w, t] for f, w, t in FORMS]
    tbl = W.table([C("Form", "words"), C("What it is", "words"), C("Opens", "words", br=True)], rows, size="mid")
    return (head("mara@example.org", meta(200))
            + W.notice("note", "A NIP-05 name is not resolved: BigBrotr never asks another host",
                       "To find the key of this name, a program asks the host of the name. This installation asks no "
                       "host that a visitor names. Paste the npub of the key.",
                       "From v0.9 the box searches the stored profiles for this text: the profiles that state this "
                       "name, as written, not checked.")
            + W.block("forms", "The forms it takes", tbl, aside=f"<code>nsec1…</code> is refused, never stored")
            + log_line())


def pages():
    return [
        W.Page("go-choice.html", "/go", "Event or author", choice_body(),
               state="64 hex characters that are an event id and a public key", own_box=True),
        W.Page("go-not-found.html", "/go", "Not found here", not_found_body(), status=404,
               state="64 hex characters that are neither", own_box=True),
        W.Page("go-relay-unknown.html", "/go", "Relay not known here", relay_unknown_body(), status=404,
               state="a relay URL that is not in the registry", own_box=True),
        W.Page("go-secret.html", "/go", "Refused: a secret key", secret_body(), status=400,
               state="a secret key: refused, not stored", own_box=True),
        W.Page("go-forms.html", "/go", "Forms of the box", forms_body(),
               state="any other input, before search (v0.9)", own_box=True),
        W.Page("go-nip05.html", "/go", "A NIP-05 name is not resolved", nip05_body(),
               state="a NIP-05 name: never resolved, no request leaves the host", own_box=True),
    ]
