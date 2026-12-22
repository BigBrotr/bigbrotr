"""One way to write a quantity, a time and an id, for every generator of the specimen.

Rule 1 of the design: mono is the record, the text face is the words about it. So the digits of a quantity are
mono and its unit is in the text face; a stored time and an id are mono. A page writes the same HTML by hand:
the rendered checks (tools/render.py) fail when a page does not.

    count(216317536)                 216,317,536
    quantity("88", "ms")             <span class="q">88<span class="unit"> ms</span></span>
    stamp(datetime)                  2027-06-03 09:14:03 UTC          (the one form of "as of")
    ident("5c8e...6071")             the id in full, with a break point after character 32
    short("5c8e...6071")             5c8e04b7…                        (cut only at the end, never in the middle)
    relay("wss://...onion")          the address with break points after the scheme and after character 28
    relay_short("wss://...onion")    the first 16 characters of the host and …, for a chart or a sentence
"""
import html

NBSP = " "


def count(n):
    """An exact count: groups of three with a comma. An id is not a count and takes no separator."""
    return f"{n:,}"


def quantity(value, unit, cls=""):
    """A value with its unit. The value is text that is already formatted ("88", "1,204", "0.61").
    The space before the unit does not break: the two never part."""
    extra = f" {cls}" if cls else ""
    return f'<span class="q{extra}">{html.escape(str(value))}<span class="unit">{NBSP}{html.escape(unit)}</span></span>'


def share_cls(v, total):
    """The share of one part of a meter as classes, one per digit of the share in thousandths (base.css: .mh-N,
    .mt-N and .mu-N set the growth of the part). A page holds no style attribute, and a class cannot hold a number,
    so each digit has its class: 873 of 1,000 is "mh-8 mt-7 mu-3"; the whole is "mh-10"; a digit 0 has no class."""
    k = max(0, min(1000, round(1000 * v / total))) if total else 0
    if k == 1000:
        return "mh-10"
    return " ".join(f"{name}-{digit}" for name, digit in (("mh", k // 100), ("mt", k // 10 % 10), ("mu", k % 10)) if digit)


def stamp(ts):
    """A stored instant, to the second, in UTC, and it says so. The one form of "as of"."""
    return ts.strftime("%Y-%m-%d %H:%M:%S UTC")


def ident(value, at=32):
    """An id in full. It is one line when it fits, else it breaks after character `at`."""
    value = html.escape(value)
    return value if len(value) <= at else value[:at] + "<wbr>" + value[at:]


def short(value, keep=8):
    """An id where it is not the subject: the first characters and an ellipsis. Never cut in the middle."""
    return html.escape(value) if len(value) <= keep else html.escape(value[:keep]) + "…"


def relay(url, at=28):
    """A relay address in full. A long host (an onion address) may break after the scheme and after character `at`."""
    scheme, sep, rest = url.partition("://")
    if not sep:
        return ident(url, at)
    host = html.escape(rest)
    if len(rest) > at + 8:
        host = html.escape(rest[:at]) + "<wbr>" + html.escape(rest[at:])
        return html.escape(scheme + sep) + "<wbr>" + host
    return html.escape(scheme + sep) + host


def relay_short(url, keep=16):
    """A relay in a chart or in a sentence: the host without the scheme; a long host is cut at the end."""
    host = url.partition("://")[2] or url
    return html.escape(host) if len(host) <= keep + 8 else html.escape(host[:keep]) + "…"
