"""Relays by country and network (`/map`): the second tab of Relays (web.md#map). Relays by the country of the address
they answered on and by network, from the `geo` check. The page is ranked bars and two tables: it draws no map of the
world, which would give the most ink to the largest land. The CDN group stands outside the countries.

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
    "map-countries": ("/v1/relays/counts?by=country&scope=collected", None),
}


def head(sub, by="country"):
    """The page is the second tab of Relays: the title of the place, its tabs, then what this tab shows."""
    return (W.title("Relays", json=f"/v1/relays/counts?by={by}&scope=collected") + RS.relays_tabs("map")
            + W.inline(sub, "sub"))


def scope_filter():
    return W.filters([("scope", [("collected", "/map", True, S.COLLECTED), ("known", "/map?scope=known", False, S.KNOWN)])])


def network_block(span=6):
    na = '<span class="na">–</span>'
    rows = [[d(net), n(r), n(ad), n(cdn) if cdn else na] for net, r, ad, cdn in S.NETWORKS]
    rows.append([("<b><span class=\"words\">all networks</span></b>"), f"<b>{n(S.COLLECTED)}</b>", f"<b>{n(S.ADDRESSES)}</b>",
                 f"<b>{n(S.ADDRESSES_CDN)}</b>"])
    cols = [C("Network", "key"), C("Relays", "num"), C("Addresses", "num"), C("CDN", "num", k="CDN")]
    return W.block("networks", "By network",
                   W.table(cols, rows, form="plain", dense=True)
                   + W.cap("CDN: the addresses of a CDN edge, shared by many relays, counted apart. "
                           "An overlay relay (Tor, I2P, Lokinet) counts its host name as its address. Overlay relays have "
                           "no country: the geo check runs on clearnet addresses only."),
                   span=span,
                   source=W.src(["bb.relay"], json="/v1/relays/counts?by=network&scope=collected",
                                sql="SELECT network, count() AS relays\nFROM bb.relay\nWHERE state = 'active'\nGROUP BY network;"))


def cdn_block(span=6):
    return W.block("cdn", "Outside the countries",
                   W.figs([("Behind a CDN", f'{n(CDN[0])} <span class="unit">relays</span>', f"on {n(CDN[1])} addresses{SEP}no country")], "Behind a CDN")
                   + W.say("An address in the shipped CDN ranges is the edge of the CDN, not the relay: its country would be "
                           "the country of the edge. These relays are one group outside the countries."),
                   span=span,
                   source=W.src([], json="/v1/relays/counts?by=country&scope=collected", words="the registry, <code>relay_latest</code> and <code>ip_info</code>: no view", pg=True))


def normal():
    body = (head([f"{n(S.COLLECTED)} collected relays on {n(S.ADDRESSES)} addresses and {n(S.ADDRESSES_CDN)} CDN addresses",
                  "every place is the place of the address the relay answered on, seen from this installation"])
            + scope_filter()
            + W.grid(
                W.block("countries", "By country", W.chart("map-countries"),
                        aside=f"{n(S.NETWORKS[0][1] - S.CDN[0])} clearnet relays in a country or with no place{SEP}{n(S.CDN[0])} behind a CDN, apart", span=12),
                network_block(), cdn_block()))
    return W.Page("map.html", "/map", "Relays by country and network", body, place="Relays", json="/v1/relays/counts?by=country&scope=collected",
                  operator=False, public=True,
                  description=f"{S.COLLECTED:,} collected relays by the country of their address and by network. As of {S.AS_OF:%Y-%m-%d}.",
                  state="an anonymous reader: the second tab of Relays, a geo database given")


def no_geo():
    body = (head([f"{n(S.COLLECTED)} collected relays by network", "no place: no geo database"], by="network")
            + scope_filter()
            + W.notice("note", "Location not measured: no geo database in <code>[census]</code>",
                       "The census looks up each address in a geo database that the user gives "
                       "(<code>geo_database</code>); this installation has none, so no relay has a country. The network split "
                       "and the CDN group do not need it.",
                       ways=['[census] geo_database = "/path/to/country.mmdb"', "bigbrotr config check", "bigbrotr config env && docker compose up -d"])
            + W.grid(network_block(), cdn_block()))
    return W.Page("map-no-geo.html", "/map", "Relays by country and network", body, place="Relays", json="/v1/relays/counts?by=network&scope=collected",
                  state="no geo database: location not measured")


def pages():
    return [normal(), no_geo()]
