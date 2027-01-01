"""What an installation answers to the HTTP examples of the guide, against the OpenAPI document of its version
(docs/spec/api.md#openapi). An example is a `curl` line of a block <!-- test: run:<name> -->; docs/guide/session.py runs it
and keeps the answer, and tests/acceptance/pages.sh asks an installation that has data. Standard library only.
"""

import json
import re

# An example names an address of the API. Its answer has the status 200, or one of those that its comment names: `# 401`.
EXAMPLE = re.compile(r"""^curl\s[^#]*?https?://[^/\s"']+(?P<path>/v1(?:[/?][^\s"']*)?)["']?(?P<rest>[^#]*)(?P<comment>#.*)?$""")
# A line whose answer the session keeps. One with a pipe gives it to another program.
CURL = re.compile(r"^curl\s[^|]*$")
# The words of a schema that say nothing of a value.
SILENT = {"title", "description", "default", "examples", "example", "format", "$defs"}
TYPES = {"object": dict, "array": list, "string": str, "boolean": bool, "null": type(None)}


def statuses(line):
    """The statuses that a `curl` line of a page may get."""
    return re.findall(r"\b\d{3}\b", line.partition(" #")[2]) or ["200"]


def asked(line):
    """The method and the path of an example, or None for a line that asks something else."""
    m = EXAMPLE.match(line)
    if not m:
        return None
    is_post = re.search(r"\s(-X\s*POST|-d|--data\S*|--json)\b", line)
    return "POST" if is_post else "GET", m["path"].partition("?")[0]


def operation(document, method, path):
    """The operation of an address, the one with the most words in its own path: a relay can have a `/` in its name."""
    found = []
    for template, methods in document["paths"].items():
        words = re.split(r"(\{[^}]+\})", template)
        of = "".join(".+" if w == "{url}" else "[^/]+" if w.startswith("{") else re.escape(w) for w in words)
        if method.lower() in methods and re.fullmatch(of, path):
            found.append((sum(len(w) for w in words if not w.startswith("{")), methods[method.lower()]))
    return max(found, key=lambda one: one[0])[1] if found else None


def errors(document, method, path, status, body):
    """What is wrong with an answer: each "place: reason"."""
    of = operation(document, method, path)
    if of is None:
        return ["openapi.json has no %s %s" % (method, path)]
    answer = of["responses"].get(str(status))
    if answer is None:
        return ["openapi.json names no status %s for it" % status]
    try:
        value = json.loads(body)
    except ValueError:
        return ["no JSON: %r" % body[:80]]
    # a list has the form CSV too, for another `format`
    content = next(of for kind, of in answer["content"].items() if kind.endswith("json"))
    return list(unfit(document, content["schema"], value, ""))


def is_type(value, name):
    if name in ("integer", "number"):
        is_number = isinstance(value, (int, float)) and not isinstance(value, bool)
        return is_number and (name == "number" or float(value).is_integer())
    return isinstance(value, TYPES[name])


def unfit(document, schema, value, at):
    """Why a value does not fit a schema, as JSON Schema 2020-12 has the words that the document uses. Another word ends the
    check: it would else pass unread."""
    here = at or "the document"
    for word, says in schema.items():
        if word in SILENT:
            continue
        if word == "$ref":
            found = document
            for step in says.lstrip("#/").split("/"):
                found = found[step]
            yield from unfit(document, found, value, at)
        elif word == "type":
            names = [says] if isinstance(says, str) else says
            if not any(is_type(value, name) for name in names):
                yield "%s: %s is no %s" % (here, json.dumps(value)[:60], " or ".join(names))
        elif word in ("enum", "const"):
            if value not in (says if word == "enum" else [says]):
                yield "%s: %s is none of the words of its list" % (here, json.dumps(value)[:60])
        elif word == "required":
            for key in says:
                if isinstance(value, dict) and key not in value:
                    yield "%s: the key %s is missing" % (here, key)
        elif word == "properties":
            for key, of in says.items():
                if isinstance(value, dict) and key in value:
                    yield from unfit(document, of, value[key], "%s.%s" % (at, key) if at else key)
        elif word == "additionalProperties":
            for key in value if isinstance(value, dict) else ():
                if key not in schema.get("properties", {}):
                    if says is False:
                        yield "%s: the key %s is not in the schema" % (here, key)
                    elif says is not True:
                        yield from unfit(document, says, value[key], "%s.%s" % (at, key) if at else key)
        elif word == "prefixItems":
            for n, (of, item) in enumerate(zip(says, value if isinstance(value, list) else ())):
                yield from unfit(document, of, item, "%s[%d]" % (at, n))
        elif word == "items":
            for n, item in enumerate(value if isinstance(value, list) else ()):
                yield from unfit(document, says, item, "%s[%d]" % (at, n))
        elif word == "allOf":
            for of in says:
                yield from unfit(document, of, value, at)
        elif word in ("anyOf", "oneOf"):
            wrong = [list(unfit(document, of, value, at)) for of in says]
            fits = wrong.count([])
            if fits == 0:
                # the form that is nearest says the most
                yield min(wrong, key=len)[0]
            elif fits > 1 and word == "oneOf":
                yield "%s: it fits %d forms of one" % (here, fits)
        elif word in ("minimum", "maximum"):
            if is_type(value, "number") and (value < says if word == "minimum" else value > says):
                yield "%s: %s is beyond its %s, %s" % (here, value, word, says)
        elif word in ("minItems", "maxItems"):
            if isinstance(value, list) and (len(value) < says if word == "minItems" else len(value) > says):
                yield "%s: %d items, and the %s is %d" % (here, len(value), word, says)
        elif word == "pattern":
            if isinstance(value, str) and not re.search(says, value):
                yield "%s: %s does not have the form %s" % (here, json.dumps(value)[:80], says)
        else:
            raise SystemExit("answers: a schema has the word %r, which this check does not know" % word)
