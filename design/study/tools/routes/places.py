"""Relays by country and network (`/map`): the second tab of Relays (web.md#map). Relays by the country of the address
they answered on and by network, from the `geo` check. The page is ranked bars and two tables: it draws no map of the
world, which would give the most ink to the largest land. The answer is the number of countries and the first one.

Files: map.html (a geo database is given), map-no-geo.html (none: location not measured).
"""
import sample as S
import web as W
from routes import relays as RS
from web import C, SEP, a, d, n

OTHER, NO_GEO, CDN = S.OTHER_COUNTRIES, S.NO_GEO, S.CDN
CHARTS = {
    "map-countries": {"form": "country-bars", "src": [], "src_words": "the registry, <code>relay_latest</code> and <code>ip_info</code>: no view",
                      "api": "map-countries", "asof": S.AS_OF,
                      "data": {"rows": S.COUNTRIES, "other": OTHER, "no_geo": NO_GEO, "what": "Collected relays by country",
                               "below": f"relays of the 10 countries with most relays; {OTHER[1]} relays in {OTHER[0]} other countries "
                                        f"are in the numbers; {NO_GEO[0]} relays have no place: not in the geo database; {S.CDN[0]} relays behind a CDN are apart",
                               "caption": "Collected relays by the country of the address each answered on, from the geo database "
                                          "that the operator gave. The addresses are distinct: two relays on one server count once."}},
}
API = {  # the country and the CDN group come from the geo check: no bb view has them, so the chart has no SQL twin
    "map-countries": ("/v1/relays/count?by=country&scope=collected", None),
}


def head(sub, by="country"):
    """The page is the second tab of Relays: the title of the place, its tabs, then what this tab shows."""
    return (W.title("Relays") + RS.relays_tabs("map")
            + W.inline(sub, "sub"))


def scope_choice():
    return W.choices(("Which relays", [(f"collected {n(S.COLLECTED)}", "/map", True), (f"known {n(S.KNOWN)}", "/map?scope=known", False)]))


BEHIND = (n(CDN[0]), f"behind a CDN, on {n(CDN[1])} addresses, in no country")


def network_block(span):
    na = '<span class="na">–</span>'
    rows = [[d(net), n(r), n(ad), n(cdn) if cdn else na] for net, r, ad, cdn in S.NETWORKS]
    rows.append([("<b><span class=\"words\">all networks</span></b>"), f"<b>{n(S.COLLECTED)}</b>", f"<b>{n(S.ADDRESSES)}</b>",
                 f"<b>{n(S.ADDRESSES_CDN)}</b>"])
    cols = [C("Network", "key"), C("Relays", "num"), C("Addresses", "num"), C("CDN", "num", k="CDN")]
    return W.block("networks", "By network",
                   W.table(cols, rows, form="plain", dense=True)
                   + METHOD,
                   span=span,
                   source=W.src(["bb.relay"], json="/v1/relays/count?by=network&scope=collected",
                                sql="SELECT network, count() AS relays\nFROM bb.relay\nWHERE state = 'active'\nGROUP BY network;"))


METHOD = W.how([
    "The CDN group: an address in the ranges of a CDN is the edge of the CDN, not the relay, and its country would be the country of the "
    "edge. These relays are one group outside the countries, and their addresses are counted apart.",
    "An overlay relay (Tor, I2P, Lokinet) counts its host name as its address, and has no country.",
    "Two relays on one server count one address."])


def normal():
    first, _, relays, _ = S.COUNTRIES[0]
    placed = sum(c[2] for c in S.COUNTRIES) + OTHER[1]
    body = (head(["every place is the place of the address the relay answered on, seen from this installation"])
            + W.headline(n(len(S.COUNTRIES) + OTHER[0]), "countries have a collected relay",
                         also=[(W.pct(relays / placed), f"of the relays with a place are in {first}"), BEHIND])
            + scope_choice()
            + W.grid(W.block("countries", "By country", W.chart("map-countries"), span=7), network_block(span=5)))
    return W.Page("map.html", "/map", "Relays by country and network", body, place="Relays", json="/v1/relays/count?by=country&scope=collected",
                  operator=False, public=True,
                  description=f"{S.COLLECTED:,} collected relays by the country of their address and by network. As of {S.AS_OF:%Y-%m-%d}.",
                  state="an anonymous reader: the second tab of Relays, a geo database given")


def no_geo():
    body = (head(["no place: no geo database"], by="network")
            + W.headline(n(S.COLLECTED), "collected relays", also=[(n(S.ADDRESSES), "addresses"), BEHIND])
            + scope_choice()
            + W.notice("note", "Location not measured: no geo database in <code>[census]</code>",
                       "The census looks up each address in a geo database that the user gives "
                       "(<code>geo_database</code>); this installation has none, so no relay has a country. The network split "
                       "and the CDN group do not need it.",
                       ways=['[census] geo_database = "/path/to/country.mmdb"', "bigbrotr config check", "bigbrotr config env && docker compose up -d"])
            + network_block(span=None))
    return W.Page("map-no-geo.html", "/map", "Relays by country and network", body, place="Relays", json="/v1/relays/count?by=network&scope=collected",
                  state="no geo database: location not measured")


def pages():
    return [normal(), no_geo()]
