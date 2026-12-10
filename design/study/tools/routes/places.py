"""The map (`/map`): relays by country and by network, from the `geo` check (web.md#map). The page is a table and an
SVG chart; the CDN group stands outside the countries.

Files: map.html (a geo database is given), map-no-geo.html (none: location not measured).
"""
import sample as S
import web as W
from web import C, SEP, a, d, n

OTHER, NO_GEO, CDN = S.OTHER_COUNTRIES, S.NO_GEO, S.CDN
CHARTS = {
    "map-countries": {"form": "country-bars", "src": ["bb.relay", "bb.relay_check_latest"], "api": "map-countries", "asof": S.AS_OF,
                      "data": {"rows": S.COUNTRIES, "what": "Collected relays by country",
                               "below": f"relays of the 10 countries with most relays; {OTHER[1]} relays in {OTHER[0]} other countries "
                                        "are in the table",
                               "caption": "Collected relays by the country of the address each answered on, from the geo database "
                                          "of this installation. The addresses are distinct: two relays on one server count once."}},
}
API = {
    "map-countries": ("/v1/relays/counts?by=country&scope=collected",
                      "SELECT l.country, count() AS relays\nFROM bb.relay AS r\n"
                      "JOIN bb.relay_check_latest AS l ON l.relay_url = r.url AND l.type = 'geo'\n"
                      "WHERE r.state = 'active'\nGROUP BY l.country\nORDER BY relays DESC;"),
}


def head(sub):
    return W.title("Map", json="/v1/relays/counts?by=country&scope=collected", sub=sub)


def scope_filter():
    return W.filters([("scope", [("collected", "/map", True, S.COLLECTED), ("known", "/map?scope=known", False, S.KNOWN)])])


def network_block(span=6):
    rows = [[d(net), n(r), n(ad) + (f' <span class="muted">(+{n(cdn)} CDN)</span>' if cdn else "")] for net, r, ad, cdn in S.NETWORKS]
    rows.append([("<b>all networks</b>"), f"<b>{n(S.COLLECTED)}</b>", f'<b>{n(S.ADDRESSES)}</b> <span class="muted">(+{n(S.ADDRESSES_CDN)} CDN)</span>'])
    cols = [C("Network", "key"), C("Relays", "num"), C("Addresses", "num")]
    return W.block("networks", "By network",
                   W.table(cols, rows, form="plain", dense=True)
                   + W.cap("An overlay relay (Tor, I2P, Lokinet) counts its host name as its address. Overlay relays have "
                           "no country: the geo check runs on clearnet addresses only."),
                   span=span,
                   source=W.src(["bb.relay"], json="/v1/relays/counts?by=network&scope=collected",
                                sql="SELECT network, count() AS relays\nFROM bb.relay\nWHERE state = 'active'\nGROUP BY network;"))


def cdn_block(span=6):
    return W.block("cdn", "Behind a CDN",
                   W.figs([("Relays behind a CDN", n(CDN[0]), f"on {n(CDN[1])} addresses")], "Behind a CDN")
                   + W.say("An address in the shipped CDN ranges is the edge of the CDN, not the relay: its country would be "
                           "the country of the edge. These relays are one group outside the map, never in a country."),
                   span=span,
                   source=W.src(["bb.relay_check_latest"], json="/v1/relays/counts?by=country&scope=collected"))


def countries_table():
    rows = [[d(c), nm, n(r), n(ad)] for c, nm, r, ad in S.COUNTRIES]
    rows.append([f'<span class="muted">{n(OTHER[0])} more</span>', "other countries", n(OTHER[1]), n(OTHER[2])])
    rows.append([W.unknown("no answer"), "address not in the geo database", n(NO_GEO[0]), n(NO_GEO[1])])
    cols = [C("Country", "key"), C("Name", "words", k="name"), C("Relays", "num"), C("Addresses", "num")]
    return W.table(cols, rows, form="plain", dense=True)


def normal():
    body = (head(["collected relays by the place of their address, seen from this installation"])
            + scope_filter()
            + W.say("Every place is the place of the address the relay answered on, seen from this installation, from the geo "
                    "database it was given. A relay that moves, or answers from another address elsewhere, has another place.")
            + W.grid(
                W.block("countries", "By country", W.chart("map-countries") + countries_table(),
                        aside=f"{n(S.NETWORKS[0][1])} clearnet relays", span=12,
                        source=W.src(["bb.relay", "bb.relay_check_latest"], json="/v1/relays/counts?by=country&scope=collected")),
                network_block(), cdn_block()))
    return W.Page("map.html", "/map", "Map", body, place="Map", json="/v1/relays/counts?by=country&scope=collected",
                  state="a token holder, a geo database given")


def no_geo():
    body = (head(["collected relays by network; no place: no geo database"])
            + scope_filter()
            + W.notice("note", "Location not measured: no geo database in <code>[census]</code>",
                       "The census looks up each address in a geo database that the user gives "
                       "(<code>geo_database</code>); this installation has none, so no relay has a country. The network split "
                       "and the CDN group do not need it.",
                       ways=["bigbrotr config check"])
            + W.grid(network_block(), cdn_block()))
    return W.Page("map-no-geo.html", "/map", "Map", body, place="Map", json="/v1/relays/counts?by=network&scope=collected",
                  state="no geo database: location not measured")


def pages():
    return [normal(), no_geo()]
