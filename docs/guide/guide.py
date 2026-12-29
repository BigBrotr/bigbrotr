"""The documentation site: the code of docs/guide/build and docs/guide/check (docs/spec/product.md#smaller-outputs).

Standard library only, so the build needs no network and no package: mdBook (pinned in .github/workflows/pages.yml)
renders the Markdown, and the binary of the build writes the references. Nothing it generates is committed.
"""

import argparse
import html
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

GUIDE = Path(__file__).resolve().parent
ROOT = GUIDE.parent.parent
# The pages of the site that are not versioned; the rest of docs/guide/ is the book of one version. An installation signs
# the addresses of the last three into its events, so they never move.
SITE_PAGES = {"landing.md": "index.md", "how.md": "how/index.md", "operators.md": "operators/index.md",
              "privacy.md": "privacy/index.md", "nip66.md": "nip66/index.md", "nip66-bigbrotr-1.md": "nip66/bigbrotr-1/index.md",
              "nip85-1.md": "nip85/1/index.md"}
# The address of the site: every text of the project names it.
URL = "https://bigbrotr.com/"
# Where a person reports a weakness: the foot of each page and /.well-known/security.txt name it.
SECURITY = "https://github.com/BigBrotr/bigbrotr/security/advisories/new"
# Not pages: the theme and the fixtures of docs/guide/test.
NOT_PAGES = ("theme", "tests")
# A command of the binary takes at most this long to print its help: a hang guard, never a wait.
HELP_TIMEOUT = 30

# ---------- the check ----------

FENCE = re.compile(r"^\s*(`{3,}|~{3,})\s*([^`\s]*)")
MARKER = re.compile(r"^\s*<!-- test: (\S+) -->\s*$")
# The marker of a block that an installation runs: the blocks of one name are one session (docs/guide/session.py).
SESSION = re.compile(r"run:[a-z]+")
# The image that a page names, and its version.
IMAGE = re.compile(r"ghcr\.io/bigbrotr/bigbrotr:([0-9A-Za-z.-]+)")
INLINE = re.compile(r"(`+)(?!`)(.+?)(?<!`)\1(?!`)")
# Raw HTML that could run a script or change what the page loads, and mdBook directives (an include would bring
# lines that the check never read). A fenced block is shown as text, so only prose is searched.
UNSAFE = re.compile(r"(?i)<\s*/?\s*(script|iframe|object|embed|style|link|meta|base|form|svg|math)\b|javascript:|\bon[a-z]+\s*=|\{\{#")
SHELL_STOP = ("|", "&", ";", ">", "<")
# The name of a held-out script: the files that tests/acceptance/run takes for a stage vX.Y, "$1/$2"-*.sh.
HELD_OUT = re.compile(r"v[0-9]+\.[0-9]+-[^/\0]*\.sh")


def pages(guide):
    """The Markdown files of a guide folder, sorted, without the theme and the fixtures."""
    return sorted(p for p in guide.rglob("*.md") if p.relative_to(guide).parts[0] not in NOT_PAGES)


def blocks(text):
    """Each fenced block of a page: (line number of the fence, language, lines, the marker before it or None)."""
    lines = text.split("\n")
    out, i = [], 0
    while i < len(lines):
        m = FENCE.match(lines[i])
        if not m:
            i += 1
            continue
        fence, lang, start = m.group(1), m.group(2).lower(), i
        body = []
        i += 1
        while i < len(lines) and not lines[i].strip().startswith(fence):
            body.append(lines[i])
            i += 1
        before = [line for line in lines[:start] if line.strip()]
        marker = MARKER.match(before[-1]) if before else None
        out.append((start + 1, lang, body, marker.group(1) if marker else None))
        i += 1
    return out


def prose(text):
    """The page with each line of a fenced block blank: the text that mdBook renders as Markdown and HTML, on the
    lines of the page."""
    out, inside = [], None
    for line in text.split("\n"):
        m = FENCE.match(line)
        if inside is None and m:
            inside = m.group(1)
        elif inside is not None and line.strip().startswith(inside):
            inside = None
        elif inside is None:
            out.append(line)
            continue
        out.append("")
    return "\n".join(out)


def commands(lang, body):
    """The command lines of a block: every line of an sh block, the "$ " lines of a console block; a final
    backslash joins the next line. Other blocks hold none."""
    if lang == "sh":
        raw = [line.strip() for line in body]
    elif lang == "console":
        raw = [line.strip()[2:] for line in body if line.strip().startswith("$ ")]
    else:
        return []
    out, cur = [], ""
    for line in raw:
        if line.endswith("\\"):
            cur += line[:-1].strip() + " "
            continue
        line = (cur + line).strip()
        cur = ""
        if line and not line.startswith("#"):
            out.append(line)
    if cur.strip():
        out.append(cur.strip())  # a last line that ends with a backslash
    return out


# What the build puts in the place of a line of a page: a text that the binary has, so that no page holds a second copy of
# it: the definition of a statistic, the line to cite one with, and the example answer of the API at an address.
FILL = re.compile(r"^<!-- (meaning|cite|answer): (\S+) -->$", re.M)
# A folder that `bigbrotr export` wrote: a test compares it with what this version writes.
EXPORT = "crates/jobs/tests/io/golden/jsonl/MANIFEST.json"


def filling(root, document, what, name):
    """The text for one such line, from the OpenAPI document of the binary, or for `cite: export` from a folder of the tree;
    None when there is none."""
    schemas = document["components"]["schemas"]
    if (what, name) == ("cite", "export"):
        return "```text\n%s\n```" % json.loads((root / EXPORT).read_text(encoding="utf-8"))["cite"]
    if what == "meaning":
        # one word alone: the sentence is the same in every answer of a release
        meaning = schemas.get(name, {}).get("properties", {}).get("meaning", {}).get("$ref")
        return meaning and schemas[meaning.rpartition("/")[2]]["enum"][0]
    for path, methods in document["paths"].items():
        for operation in methods.values():
            answer = operation["responses"]["200"]
            example = answer["content"]["application/json"]["example"]
            if what == "cite" and answer["description"] == "bigbrotr.%s/1" % name and "cite" in example:
                return "```text\n%s\n```" % example["cite"]
            if what == "answer" and path == name:
                return "```json\n%s\n```" % json.dumps(example, indent=2, ensure_ascii=False)
    return None


def filled(root, document, text):
    """The text of a page with each of its lines FILL filled."""
    return FILL.sub(lambda m: filling(root, document, *m.groups()), text)


def fill_errors(guide, root, document):
    """The lines FILL of a guide that nothing fills, and in the guide of the tree the statistics that no page defines."""
    errors, defined = [], []
    for page in pages(guide):
        text = page.read_text(encoding="utf-8")
        for m in FILL.finditer(text):
            if filling(root, document, *m.groups()) is None:
                errors.append("%s:%d: the binary has no %s of %s" % (
                    page.relative_to(guide), text[:m.start()].count("\n") + 1, *m.groups()))
            elif m[1] == "meaning":
                defined.append(m[2])
    questions = [name for name in document["components"]["schemas"] if filling(root, document, "meaning", name)]
    if defined:
        errors += ["%s: %d pages of the guide define it, not one" % (name, defined.count(name))
                   for name in questions if defined.count(name) != 1]
    return errors


def squash(text):
    return " ".join(text.split())


def script_lines(path):
    """The lines of a script with each backslash continuation joined, the spaces squashed and no comment line: a
    command in a comment runs in no test."""
    lines = (squash(line) for line in path.read_text(encoding="utf-8").replace("\\\n", " ").split("\n"))
    return [line for line in lines if not line.startswith("#")]


def test_script(root, marker):
    """The held-out script that a marker names, or None: a file tests/acceptance/vX.Y-*.sh, named without its
    folder. tests/acceptance/run runs exactly these, each with sh, so the mode of the file does not count; it runs
    no other file (lib.sh, run, a load script, a page), so a command held only there runs in no test."""
    path = root / "tests/acceptance" / marker
    return path if HELD_OUT.fullmatch(marker) and path.is_file() else None


def bigbrotr_args(line):
    """The arguments of a bigbrotr command line, up to the first pipe or redirection; None when the line does not
    run bigbrotr."""
    try:
        words = shlex.split(line, comments=True)
    except ValueError:
        return None
    if not words or words[0] not in ("bigbrotr", "./bigbrotr"):
        return None
    args = []
    for w in words[1:]:
        if w.startswith(SHELL_STOP) or re.match(r"^\d>", w):
            break
        args.append(w)
    return args


def clean_env():
    """The environment of every run of the binary: no BIGBROTR_* variable or secret of the caller, so a value of the
    caller never shows in a page and the output is the same on every host."""
    return {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LANG": "C.UTF-8", "NO_COLOR": "1", "HOME": "/nonexistent"}


def parses(binary, args):
    """None when the binary takes these words and flags (clap parses them, then --help stops it); else the error."""
    try:
        r = subprocess.run([str(binary), *args, "--help"], capture_output=True, text=True, env=clean_env(),
                           timeout=HELP_TIMEOUT)
    except subprocess.TimeoutExpired:
        return "no answer within %d s" % HELP_TIMEOUT
    if r.returncode == 0:
        return None
    return (r.stderr.strip().split("\n") or ["exit %d" % r.returncode])[0]


def summary_pages(guide):
    """The pages that SUMMARY.md links, in its order."""
    return re.findall(r"\]\(\.?/?([^)#\s]+\.md)\)", (guide / "SUMMARY.md").read_text(encoding="utf-8"))


def session_commands(guide):
    """Each command of a block run:<name>, in the order of SUMMARY.md: (name, "page:line" of its block, command)."""
    out = []
    for rel in summary_pages(guide):
        if (guide / rel).is_file():
            for line_no, lang, body, marker in blocks((guide / rel).read_text(encoding="utf-8")):
                if marker and SESSION.fullmatch(marker):
                    out += [(marker, "%s:%d" % (rel, line_no), c) for c in commands(lang, body)]
    return out


def check(guide, root=ROOT, binary=None):
    """The errors of a guide folder: each "file:line: reason". Rules (docs/spec/product.md#smaller-outputs, every
    command shown runs in a test):
    - a block of language sh or console holds commands; the last line before it that is not blank is
      <!-- test: docs --> (the docs job of pages.yml runs it), <!-- test: run:<name> --> (the same job runs it on an
      installation, in one session with the other blocks of the name) or <!-- test: <script> --> (a held-out script
      that tests/acceptance/run runs, named vX.Y-<name>.sh without its folder, that holds each command line of the
      block outside a comment line);
    - a block of any other language holds no "$ " line, so no command hides in an output block;
    - the prose holds no script, frame, style, form or event attribute, and no mdBook directive;
    - an image of BigBrotr in a page or in README.md has the version of the workspace;
    - each command line of README.md, and of a page of no version (the landing page), is one of a block run:<name> of
      the guide, so such a block names no test itself;
    - with a binary: each bigbrotr command line, and each inline code span that starts with "bigbrotr ", parses with
      that binary, so a page that names a command or a flag that does not exist fails;
    - with a binary: it has the text for each line FILL, and a guide that defines one statistic defines each one once;
    - every page of the book is in SUMMARY.md, so no page is left out of the site."""
    errors = []
    for page in pages(guide):
        rel = page.relative_to(guide)
        text = page.read_text(encoding="utf-8")
        lines = []
        for line_no, lang, body, marker in blocks(text):
            cmds = commands(lang, body)
            where = "%s:%d" % (rel, line_no)
            if lang not in ("sh", "console"):
                if any(line.strip().startswith("$ ") for line in body):
                    errors.append("%s: a \"$ \" line in a %s block: a command goes in an sh or console block" % (where, lang or "plain"))
                continue
            if not cmds:
                errors.append("%s: a %s block with no command" % (where, lang))
                continue
            lines += [(where, c) for c in cmds]
            if rel.as_posix() in SITE_PAGES:
                continue
            if marker is None:
                errors.append("%s: a command block that names no test: put <!-- test: docs --> or <!-- test: <script> --> before it" % where)
            elif marker != "docs" and not SESSION.fullmatch(marker):
                script = test_script(root, marker)
                if script is None:
                    errors.append("%s: the test script %s is no held-out script: name a file vX.Y-<name>.sh of tests/acceptance/" % (where, marker))
                    continue
                held = script_lines(script)
                for c in cmds:
                    if not any(squash(c) in line for line in held):
                        errors.append("%s: the test script %s does not hold the command: %s" % (where, marker, c))
        body = prose(text)
        for m in UNSAFE.finditer(body):
            errors.append("%s:%d: unsafe markup %r: the site has no script, style or form of a page" % (
                rel, body[:m.start()].count("\n") + 1, m.group(0)))
        for m in INLINE.finditer(body):
            span = m.group(2).strip()
            if span.startswith(("bigbrotr ", "./bigbrotr ")) and not re.search(r"[<>]|\.\.\.", span):
                lines.append(("%s:%d" % (rel, body[:m.start()].count("\n") + 1), span))
        if binary is not None:
            for where, c in lines:
                args = bigbrotr_args(c)
                if args is not None:
                    err = parses(binary, args)
                    if err:
                        errors.append("%s: bigbrotr does not take %r: %s" % (where, c, err))
    if binary is not None and any(FILL.search(page.read_text(encoding="utf-8")) for page in pages(guide)):
        errors += fill_errors(guide, root, json.loads(run(binary, "schema", "openapi")))
    readme = root / "README.md"
    if guide == root / "docs/guide":
        typed = {squash(c) for _, _, c in session_commands(guide)}
        for page in [p for p in (readme, *(guide / name for name in SITE_PAGES)) if p.is_file()]:
            for line_no, lang, body, _ in blocks(page.read_text(encoding="utf-8")):
                for c in commands(lang, body):
                    if squash(c) not in typed:
                        errors.append("%s:%d: no block run:<name> of the guide holds the command: %s" % (page.name, line_no, c))
    if (root / "Cargo.toml").is_file():
        version = workspace_version(root)
        for page in [*pages(guide), *([readme] if readme.is_file() else [])]:
            for named in IMAGE.findall(page.read_text(encoding="utf-8")):
                if named != version:
                    errors.append("%s: the image of BigBrotr has the version %s, not %s" % (page.name, named, version))
    listed = set(summary_pages(guide))
    for page in pages(guide):
        rel = page.relative_to(guide).as_posix()
        if rel not in listed and rel != "SUMMARY.md" and rel not in SITE_PAGES:
            errors.append("%s: the page is not in SUMMARY.md, so the site leaves it out" % rel)
    return errors


# ---------- the references, generated from the binary ----------


class NoCommand(SystemExit):
    """The binary refused a command as one that it does not have, or with other arguments (exit 2)."""


def run(binary, *args):
    r = subprocess.run([str(binary), *args], capture_output=True, text=True, env=clean_env(), timeout=HELP_TIMEOUT)
    if r.returncode != 0:
        kind = NoCommand if r.returncode == 2 else SystemExit
        raise kind("build: bigbrotr %s exited %d: %s" % (" ".join(args), r.returncode, r.stderr.strip()))
    return r.stdout


def help_commands(text):
    """The commands that a help lists, in order and once: each stands two columns in, and no option does. Those of
    `bigbrotr` itself are in groups, and `config` is in two."""
    listed = text.split("\nGlobal options:\n")[0]
    return list(dict.fromkeys(re.findall(r"^  ([a-z][a-z0-9-]*)(?:\s|$)", listed, re.M)))


def pre(text):
    """A block of program output as raw HTML: every character escaped, so no output of the binary becomes markup."""
    return '<pre class="code">%s</pre>' % html.escape(text.rstrip("\n"))


def reference_commands(binary):
    """One section per command of bigbrotr --help, one subsection per subcommand, each with its help text."""
    top = run(binary, "--help")
    out = ["# Command line", "",
           "Generated from `bigbrotr --help` and the help of each command, by the binary of this version.", "",
           pre(top), ""]

    def walk(words, level):
        text = run(binary, *words, "--help")
        out.extend(["#" * level + " bigbrotr " + html.escape(" ".join(words)), "", pre(text), ""])
        for sub in help_commands(text):
            walk(words + [sub], min(level + 1, 4))

    for command in help_commands(top):
        walk([command], 2)
    return "\n".join(out)


def md_cells(line):
    """The cells of one row of a Markdown table; \\| is a | inside a cell."""
    return [c.strip().replace("\\|", "|") for c in re.split(r"(?<!\\)\|", line.strip().strip("|"))]


def cell(text):
    """One cell of a reference table: escaped, a `name` in code and a URL as a link."""
    text = re.sub(r"`([^`]+)`", lambda m: "<code>%s</code>" % m.group(1), html.escape(text, quote=False))
    return re.sub(r"^https://[a-z0-9./#-]+$", lambda m: '<a href="%s">%s</a>' % (m.group(0), m.group(0)), text)


def tables(name, text):
    """The Markdown tables of text, what bigbrotr schema <name> prints, each a (title, head, rows): the title is the
    "## " line above the table, None with no such line."""
    out, title, lines = [], None, text.split("\n") + [""]
    block = []
    for line in lines:
        if line.startswith("|"):
            block.append(line)
            continue
        if block:
            if len(block) < 3 or not set(block[1]) <= set("|-: "):
                raise SystemExit("build: bigbrotr schema %s printed no Markdown table" % name)
            head, rows = md_cells(block[0]), [md_cells(row) for row in block[2:]]
            for r in rows:
                if len(r) != len(head):
                    raise SystemExit("build: a row of bigbrotr schema %s has %d cells, not %d: %s" % (
                        name, len(r), len(head), r))
            out.append((title, head, rows))
            block, title = [], None
        if line.startswith("## "):
            title = line[3:]
    if not out:
        raise SystemExit("build: bigbrotr schema %s printed no Markdown table" % name)
    return out


def reference(binary, name, title, text, row_id):
    """The page of bigbrotr schema <name>, from the tables that it prints."""
    head = "# %s\n\nGenerated from `bigbrotr schema %s` by the binary of this version.\n\n" % (title, name)
    return head + tables_html(tables(name, run(binary, "schema", name)), text, row_id)


def tables_html(tables, text, row_id):
    """Tables as escaped HTML. text names the columns that hold sentences, whose lines wrap; row_id(title of the table,
    cells) is the anchor of a row."""
    parts = []
    for heading, head, rows in tables:
        if heading:
            parts += ["## " + html.escape(heading, quote=False), ""]
        tds = ['<td class="w">%s</td>' if h in text else "<td>%s</td>" for h in head]
        body = "\n".join('<tr id="%s">%s</tr>' % (
            html.escape(row_id(heading, r), quote=True), "".join(td % cell(c) for td, c in zip(tds, r))) for r in rows)
        parts += ['<div class="scroll-x"><table class="tbl rows"><thead><tr>%s</tr></thead><tbody>'
                  % "".join("<th>%s</th>" % html.escape(c) for c in head), body, "</tbody></table></div>", ""]
    return "\n".join(parts)


def slug(text):
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def reference_configuration(binary):
    """One table per table of bigbrotr.toml, the anchor of a key its path: #collect-relays."""
    return reference(binary, "config", "Configuration keys", {"Type"},
                     lambda table, r: slug("%s %s" % (table, r[0])))


def reference_metrics(binary):
    return reference(binary, "metrics", "Metrics", {"Help"}, lambda _, r: r[0].strip("`"))


def reference_alerts(binary):
    """The page that each alert names, docs/<version>/alerts#disk-low: the anchor of a rule is the one that it prints."""
    return reference(binary, "alerts", "Alerts", {"Condition", "What it says", "Fix"},
                     lambda _, r: r[-1].rpartition("#")[2])


def kind(schema, defs):
    """The JSON types that a value of the schema can have, the words of a list in place of its type."""
    if "$ref" in schema:
        return kind(defs[schema["$ref"].rpartition("/")[2]], defs)
    if "const" in schema or "enum" in schema:
        return ["`%s`" % (v if isinstance(v, str) else json.dumps(v)) for v in schema.get("enum", [schema.get("const")])]
    types = schema.get("type", [])
    found = [types] if isinstance(types, str) else list(types)
    for part in ("anyOf", "oneOf", "allOf"):
        for variant in schema.get(part, []):
            found += [k for k in kind(variant, defs) if k not in found]
    return found


def fields(schema, defs, at=""):
    """Every key of a JSON Schema: its path, `[]` for the items of an array and `*` for a key of any name, and its
    schema."""
    if "$ref" in schema:
        yield from fields(defs[schema["$ref"].rpartition("/")[2]], defs, at)
    for name, field in schema.get("properties", {}).items():
        path = at + "." + name if at else name
        yield path, field
        yield from fields(field, defs, path)
    for part in ("anyOf", "oneOf", "allOf"):
        for variant in schema.get(part, []):
            yield from fields(variant, defs, at)
    if isinstance(schema.get("items"), dict):
        yield from fields(schema["items"], defs, at + "[]")
    if isinstance(schema.get("additionalProperties"), dict):
        yield from fields(schema["additionalProperties"], defs, at + ".*")


def api(binary):
    """What the version of the binary answers with: its OpenAPI document, and beside the documents of the API each one
    that only a command prints."""
    document = json.loads(run(binary, "schema", "openapi"))
    schemas = document["components"]["schemas"]
    for name in documents(binary):
        if name not in schemas:
            schemas[name] = json.loads(run(binary, "schema", "json", name))
    return document


def reference_changes(binary, before, work):
    """What the API and the documents have, changed or lost since the tag before, whose binary is `before`: a path with
    no file where the binary is not at hand, None for the first tag."""
    head = "# API changes\n\n"
    if before is None:
        return head + "No earlier tag exists: this is the first version with an API.\n"
    if not before.is_file():
        return head + ("The binary of the version before this one was not there when this page was built, so the two are "
                       "not compared.\n")
    try:
        older = api(before)
    except NoCommand:
        # The binary of a tag stays as it is: it lacks what a later version asks.
        return head + ("The version before this one has no command that prints its API as this one reads it, so the two "
                       "are not compared.\n")
    files = [work / "api-before.json", work / "api.json"]
    for file, document in zip(files, (older, api(binary))):
        file.write_text(json.dumps(document), encoding="utf-8")
    text = run(binary, "schema", "changes", *map(str, files))
    head += ("What the HTTP API and the documents of `--json` have, changed or lost since version %s. A client that "
             "ignores a field and accepts a word that it does not know needs only the lines that say more than \"added\"."
             "\n\n" % html.escape(older["info"]["version"]))
    if "\n|" not in text:
        return head + html.escape(text)
    return head + tables_html(tables("changes", text), {"Meaning"}, lambda of, r: slug("%s %s" % (of, r[0])))


def reference_dictionary(binary, root):
    """Every field of every document and every column of every view, each with its meaning."""
    parts = ["# Data dictionary", "",
             "Every field of the JSON documents and every column of the SQL views `bb.*`, generated from `bigbrotr schema "
             "json` and `bigbrotr schema docs` of this version. The label is the word for the field on a page and at the "
             "head of a column.", ""]
    found = []
    for name in documents(binary):
        schema = json.loads(run(binary, "schema", "json", name))
        rows, defs = {}, schema.get("$defs", {})
        for path, field in fields(schema, defs):
            # the items of a list can have more than one form, and a key a meaning in each
            _, types, meanings = rows.setdefault(path, (field["title"], [], []))
            types += [k for k in kind(field, defs) if k not in types]
            meanings += [m for m in [field["description"]] if m not in meanings]
        found.append(("bigbrotr." + name, ["Field", "Label", "Type", "Meaning"], [
            [path, label, " or ".join(types) or "any", " Or: ".join(meanings)]
            for path, (label, types, meanings) in rows.items()]))
    views = (root / "migrations/clickhouse/SCHEMA.md").read_text(encoding="utf-8")
    found += tables("docs", views)
    parts.append(tables_html(found, {"Type", "Meaning", "Comment"},
                             lambda table, r: "%s-%s" % (table, r[0].replace("[]", ""))))
    return "\n".join(parts)


def documents(binary):
    """The name of every JSON document, one per line as the binary prints them."""
    names = run(binary, "schema", "json").splitlines()
    if not names:
        raise SystemExit("build: bigbrotr schema json names no document")
    for name in names:
        # The words of a schema name: lower case, digits and "_" (bigbrotr.stats.authors/1, api.md#documents).
        # The name is a file of the site, so no other character passes.
        if not re.fullmatch(r"[a-z0-9_]+(\.[a-z0-9_]+)*", name):
            raise SystemExit("build: bigbrotr schema json names a document %r that is not the words of a schema name"
                             % name)
    return names


def reference_schemas(binary, out_dir):
    """One section per document: the JSON Schema of its --json output, also written as a file beside the page."""
    parts = ["# JSON documents", "",
             "Generated from `bigbrotr schema json <name>` by the binary of this version. Each schema is also a "
             "file in `schemas/`.", ""]
    (out_dir / "schemas").mkdir(parents=True, exist_ok=True)
    for name in documents(binary):
        text = run(binary, "schema", "json", name)
        json.loads(text)
        file = "schemas/%s.json" % name
        (out_dir / file).write_text(text, encoding="utf-8")
        parts += ["## bigbrotr.%s" % name, "", '<p><a href="%s">%s</a></p>' % (file, file), "", pre(text), ""]
    return "\n".join(parts)


def takes(schema, defs):
    """What a parameter takes: a type or the words of a list, the pattern, the limits and the default."""
    of = schema["items"] if schema.get("type") == "array" else schema
    out = ("" if of is schema else "list of ") + " or ".join(kind(of, defs))
    if "pattern" in of:
        out += " `%s`" % of["pattern"]
    for word, key in ((" from ", "minimum"), (" to ", "maximum")):
        if key in of:
            out += word + str(of[key])
    return out + (", default `%s`" % schema["default"] if "default" in schema else "")


def reference_api(binary, out_dir):
    """One section per address of the HTTP API: what it takes, what it answers with and one answer, all from the OpenAPI
    document of the binary, which is also a file beside the page."""
    text = run(binary, "schema", "openapi")
    (out_dir / "openapi.json").write_text(text, encoding="utf-8")
    document = json.loads(text)
    defs = document["components"]["schemas"]
    routes = [("%s %s" % (method.upper(), path), operation)
              for path, methods in document["paths"].items() for method, operation in methods.items()]
    parts = ["# HTTP API", "",
             "Generated from `bigbrotr schema openapi` by the binary of this version. That document is also a file, "
             "[openapi.json](openapi.json), and an installation gives it at `/openapi.json`.", "",
             "<p>%s %s</p>" % (cell(document["info"]["description"]),
                               cell(document["components"]["securitySchemes"]["bearer"]["description"])), "",
             "A program sends the token in the header `Authorization: Bearer <token>`. `bigbrotr token new <name>` makes one, "
             "and [Operate](../operate.md#pages) says at which address an installation answers.", "",
             *("- [%s](#%s)" % (html.escape(name), slug(name)) for name, _ in routes), ""]
    for name, operation in routes:
        answers = operation["responses"]
        # {} among its ways to ask: with no token.
        scopes = [] if {} in operation["security"] else [s for way in operation["security"] for s in way["bearer"]]
        parts += ["## %s { #%s }" % (html.escape(name), slug(name)), "",
                  "<p>%s.%s</p>" % (cell(squash(operation["summary"])), "".join(
                      " It answers only to a token with the scope <code>%s</code>." % html.escape(s) for s in scopes)), ""]
        rows = [["`%s`" % p["name"], p["in"] + (", required" if p["required"] else ""), takes(p["schema"], defs),
                 p["description"]] for p in operation.get("parameters", [])]
        if "requestBody" in operation:
            body = operation["requestBody"]
            schema = body["content"]["application/json"]["schema"]
            parts += ["<p>Its body: %s</p>" % cell(body["description"]), ""]
            rows += [["`%s`" % key, "body", takes(field, defs), field["description"]]
                     for key, field in schema["properties"].items()]
        if rows:
            parts.append(tables_html([(None, ["Parameter", "In", "Takes", "Meaning"], rows)], {"Takes", "Meaning"},
                                     lambda _, r: "%s.%s" % (slug(name), r[0].strip("`"))))
        # A document has its fields in the data dictionary, under its name; the anchor is the one that mdBook makes of it.
        named = " or ".join("[%s](dictionary.md#%s)" % (d, re.sub(r"[^a-z0-9_]", "", d.partition("/")[0]))
                            for d in answers["200"]["description"].split(" or "))
        refused = "; ".join("`%s` %s" % (status, answer["description"])
                            for status, answer in answers.items() if status >= "400")
        parts += ["It answers with %s. It refuses with %s." % (named, refused), "",
                  '<details class="fold"><summary>One answer</summary>', "",
                  pre(json.dumps(answers["200"]["content"]["application/json"]["example"], indent=2, ensure_ascii=False)),
                  "", "</details>", ""]
    return "\n".join(parts)


def ordinary(name, command):
    """The sort key of the screens of one command, the ordinary one first: the one with the name of the command, else the
    shortest name."""
    words = command.split() or ["bigbrotr"]
    return (name.split("/")[1] != "-".join(words[1:] or words), len(name), name)


def reference_screens(root, out_dir):
    """One section per folder of the reference screens (docs/spec/cli.md#reference-screens): the ordinary screen of each
    command, as its file has it, and a link to each other one, a file beside the page. They are files of the tree, which a
    test compares with what this version prints."""
    folder = root / "crates/bigbrotr/screens"
    screens = {p.relative_to(folder).with_suffix("").as_posix(): p.read_text(encoding="utf-8")
               for p in sorted(folder.glob("*/*.txt"))}
    if not screens:
        raise SystemExit("build: %s holds no screen" % folder)
    commands = {}
    for name, text in screens.items():
        # the words of the command are those before the first flag, argument or placeholder of its line
        said = re.match(r"\$ bigbrotr((?: [a-z][a-z-]*(?= |$))*)", text.split("\n", 1)[0])
        if said is None:
            raise SystemExit("build: the first line of the screen %s is no command" % name)
        commands.setdefault((name.split("/")[0], said.group(1).strip()), []).append(name)
    parts = ["# Terminal screens", "",
             "What each command prints on a terminal of 80 columns in the ordinary case. The links under it are its other "
             "cases, each a text file; a name that ends with `.120` is the same screen on a terminal of 120 columns. Every "
             "value is an example.", ""]
    section = None
    for (of, command), names in commands.items():
        if of != section:
            section = of
            parts += ["## " + html.escape(section), ""]
        first, *others = sorted(names, key=lambda name: ordinary(name, command))
        parts += ["### " + html.escape(first), "", pre(screens[first]), ""]
        links = []
        for name in sorted(others):
            file = out_dir / "screens" / (name + ".txt")
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(screens[name], encoding="utf-8")
            links.append('<a href="screens/%s.txt">%s</a>' % (html.escape(name), html.escape(name.split("/")[1])))
        if links:
            parts += ["<p>%s</p>" % " · ".join(links), ""]
    return "\n".join(parts)


# ---------- the build ----------


def workspace_version(root):
    return tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]


def same_build(binary, root, commit):
    """The binary and the guide come from one commit: the binary prints the workspace version of the tree of the guide
    and, after a "+", the first 7 digits of the commit of that tree. A release names no commit (docs/spec/collect.md
    #user-agent): a plain version passes, and the check of every command catches one of another commit."""
    plain = "bigbrotr %s" % workspace_version(root)
    want = "%s+%s" % (plain, commit[:7])
    # The schema and the target follow the version (docs/spec/cli.md).
    got = " ".join(run(binary, "--version").split()[:2])
    if got not in (plain, want):
        raise SystemExit("build: the binary prints %r but the guide is of %r: build both from one commit" % (got, want))


def text_hbs(text):
    """Text for the template: HTML escaped, and no brace, so a title is never a Handlebars expression."""
    return html.escape(text).replace("{", "&#123;").replace("}", "&#125;")


def chapters(summary):
    """The pages of a book from its SUMMARY.md: a group (title or None, its pages) per part title, each page a (title,
    path)."""
    groups = [(None, [])]
    for line in summary.split("\n"):
        part = re.match(r"^# (.+)$", line.strip())
        link = re.match(r"^(?:[-*] )?\[(.+?)\]\(\.?/?([^)\s]+\.md)\)$", line.strip())
        if part and part.group(1) != "Summary":
            groups.append((part.group(1), []))
        elif link:
            groups[-1][1].append(link.groups())
    return [group for group in groups if group[1]]


def nav(summary):
    """The list of pages of a book. The links start at {{ path_to_root }} and the current page gets aria-current, both per
    page by mdBook."""
    item = lambda name, path: '<li><a href="{{ path_to_root }}%s"{{#if (eq path "%s")}} aria-current="page"{{/if}}>%s</a></li>' % (
        html.escape(path[:-3] + ".html", quote=True), text_hbs(path), text_hbs(name))
    out = ["<div>%s<ul>%s</ul></div>" % ('<p class="grp">%s</p>' % text_hbs(title) if title else "",
                                         "".join(item(*page) for page in found)) for title, found in chapters(summary)]
    return '<div class="cols">%s</div>' % "".join(out)


def theme(guide, dst, up, docs, label, commit, summary=None):
    """The theme of one book, with the paths from the book to the site root and to the documents, the version label, the
    commit and the list of pages. A book with no summary holds single pages: no list, no page before or after. The menu
    names the blog when docs/blog/ of the same tree has a post."""
    dst.mkdir(parents=True)
    text = (guide / "theme/index.hbs").read_text(encoding="utf-8")
    for part, there in (("book", summary is not None), ("blog", any((guide.parent / "blog").glob("*.md")))):
        if not there:
            text = re.sub(r"\{\{!-- %s --\}\}.*?\{\{!-- end --\}\}\n?" % part, "", text, flags=re.S)
    for key, value in (("@UP@", up), ("@DOCS@", docs), ("@LABEL@", text_hbs(label)), ("@COMMIT@", text_hbs(commit)),
                       ("@SECURITY@", SECURITY),
                       ("@SHAPE@", "front" if summary is None else "dsite"), ("@NAV@", nav(summary or ""))):
        text = text.replace(key, value)
    (dst / "index.hbs").write_text(text, encoding="utf-8")


def assets(dst, root):
    """The product stylesheet, its fonts and the mark from design/ of the same tree, and the guide stylesheet."""
    system = root / "design/study/system"
    dst.mkdir(parents=True)
    shutil.copy2(system / "bigbrotr.css", dst / "bigbrotr.css")
    shutil.copytree(system / "fonts", dst / "fonts", ignore=shutil.ignore_patterns("src"))  # the licence files go with the fonts
    (dst / "mark").mkdir()
    for name in ("favicon.svg", "small.svg"):
        shutil.copy2(system / "mark" / name, dst / "mark" / name)
    shutil.copy2(root / "docs/guide/theme/guide.css", dst / "guide.css")


def mdbook(src, out, title, mdbook_bin):
    (src.parent / "book.toml").write_text("\n".join([
        "[book]", "title = %s" % json.dumps(title), 'language = "en"', 'src = "src"', "",
        # No preprocessor: an include or a playground directive would bring text the check never read.
        "[build]", "create-missing = false", "use-default-preprocessors = false", "",
        "[output.html]", 'theme = "theme"', "no-section-label = true", "",
        "[output.html.print]", "enable = false", "",
        "[output.html.search]", "enable = false", ""]), encoding="utf-8")
    r = subprocess.run([mdbook_bin, "build", "--dest-dir", str(out), str(src.parent)], capture_output=True, text=True,
                       env=dict(os.environ, RUST_LOG="warn"))
    if r.returncode != 0 or "WARN" in r.stderr or "ERROR" in r.stderr:
        raise SystemExit("build: mdbook failed in %s:\n%s" % (src.parent, r.stderr))
    # mdBook writes the scripts, fonts and stylesheets of its own theme too: no page links them.
    for p in out.iterdir():
        if p.name in ("css", "fonts", "FontAwesome", "404.html", "toc.html", ".nojekyll") or (
                p.is_file() and p.suffix in (".js", ".css", ".png") and p.parent == out) or (
                p.is_file() and p.name.startswith("favicon")):
            shutil.rmtree(p) if p.is_dir() else p.unlink()
    # It leaves every file .md out, and one of them is the licence of a font.
    for p in (src / "assets").rglob("*.md"):
        shutil.copy2(p, out / p.relative_to(src))
    # What its own stylesheet and a looser policy would need: a control around each picture that shows it a second time,
    # and a style on each cell of an aligned column.
    for p in out.rglob("*.html"):
        text = p.read_text(encoding="utf-8")
        text = re.sub(r'<label class="checkbox-label"><input[^>]*>(<img[^>]*>)<span class="img-wrapper"><img[^>]*></span></label>',
                      r"\1", text)
        text = re.sub(r'(<t[hd]) style="text-align: ?(\w+);?"', r'\1 class="to-\2"', text)
        p.write_text(text, encoding="utf-8")


# What a page has beside plain Markdown: a comment, the place of a heading, and the HTML that the references write. A
# fenced block is matched first, so nothing inside one is changed.
NOT_PLAIN = re.compile(
    r"^ *(?P<fence>`{3,}|~{3,}).*?^ *(?P=fence)[^\n]*$|<!--.*?-->\n?|^(?P<head>#+ [^\n]*?) *\{ *#(?P<place>[^\s}]+) *\}$"
    r"|<pre class=\"code\">(?P<code>.*?)</pre>|<div class=\"scroll-x\">(?P<table>.*?)</div>|<p>(?P<text>.*?)</p>"
    r"|<details class=\"fold\"><summary>(?P<fold>.*?)</summary>|</details>\n*", re.M | re.S)


def plain(text):
    """A page as plain Markdown, each place that a link can name kept as an <a id>."""

    def words(cell):
        cell = re.sub(r"<code>(.*?)</code>", lambda m: "`%s`" % html.unescape(m.group(1)), cell)
        return re.sub(r'<a href="([^"]*)">(.*?)</a>', r"[\2](\1)", cell)

    def row(cells):
        return "| %s |" % " | ".join(words(c).replace("|", "\\|") for c in cells)

    def part(m):
        if m["fence"]:
            return m[0]
        if m["head"]:
            return '%s <a id="%s"></a>' % (m["head"], m["place"])
        if m["code"] is not None:
            mark = "`" * max([3, *(len(run) + 1 for run in re.findall("`+", m["code"]))])
            return "%s\n%s\n%s" % (mark, html.unescape(m["code"]), mark)
        if m["table"]:
            head = re.findall(r"<th>(.*?)</th>", m["table"])
            rows = [['<a id="%s"></a>%s' % (place, cells[0]), *cells[1:]] for place, cells in (
                (place, re.findall(r"<td[^>]*>(.*?)</td>", tds, re.S))
                for place, tds in re.findall(r'<tr id="([^"]*)">(.*?)</tr>', m["table"], re.S))]
            return "\n".join([row(head), "|" + "---|" * len(head), *map(row, rows)])
        return words(m["text"]) if m["text"] else m["fold"] + ":" if m["fold"] else ""

    return NOT_PLAIN.sub(part, text)


def beside(book, guide):
    """What only a built page can say: the list of its heads, when it has more than one, and the source of a page that is
    written by hand."""
    for file in book.rglob("*.html"):
        text = file.read_text(encoding="utf-8")
        heads = re.findall(r'<h2 id="([^"]+)"><a class="header" href="[^"]*">(.*?)</a></h2>', text)
        page = file.relative_to(book).with_suffix(".md")
        listed = '<nav class="otp" aria-label="On this page"><h2>On this page</h2><ol>%s</ol></nav>' % "".join(
            '<li><a href="#%s">%s</a></li>' % head for head in heads) if len(heads) > 1 else ""
        edit = ('<p class="edit"><a href="https://github.com/BigBrotr/bigbrotr/edit/dev/docs/guide/%s">Edit this page</a></p>'
                % page.as_posix()) if (guide / page).is_file() else ""
        file.write_text(text.replace("<!-- heads -->", listed).replace("<!-- source -->", edit), encoding="utf-8")


def build_book(root, binary, out, label, commit, work, mdbook_bin, before):
    """One version of the documents: the pages of docs/guide/ of the tree, the references from its binary. `before`: the
    binary of the tag before, a path with no file where it is not at hand, None for the first one. A tag keeps this
    function for good and every later build calls it (tag_book): its name and these arguments never change."""
    same_build(binary, root, commit)
    guide = root / "docs/guide"
    errors = check(guide, root, binary)
    if errors:
        raise SystemExit("build: docs/guide/check fails for %s:\n%s" % (label, "\n".join(errors)))
    src = work / "src"
    document = json.loads(run(binary, "schema", "openapi"))
    for page in pages(guide):
        rel = page.relative_to(guide).as_posix()
        if rel not in SITE_PAGES:
            (src / rel).parent.mkdir(parents=True, exist_ok=True)
            (src / rel).write_text(filled(root, document, page.read_text(encoding="utf-8")), encoding="utf-8")
    ref = src / "reference"
    ref.mkdir(parents=True, exist_ok=True)
    (ref / "commands.md").write_text(reference_commands(binary), encoding="utf-8")
    (ref / "configuration.md").write_text(reference_configuration(binary), encoding="utf-8")
    (ref / "api.md").write_text(reference_api(binary, ref), encoding="utf-8")
    (ref / "metrics.md").write_text(reference_metrics(binary), encoding="utf-8")
    (ref / "schemas.md").write_text(reference_schemas(binary, ref), encoding="utf-8")
    (ref / "changes.md").write_text(reference_changes(binary, before, work), encoding="utf-8")
    (ref / "dictionary.md").write_text(reference_dictionary(binary, root), encoding="utf-8")
    (ref / "screens.md").write_text(reference_screens(root, ref), encoding="utf-8")
    (src / "alerts.md").write_text(reference_alerts(binary), encoding="utf-8")
    assets(src / "assets", root)
    # /docs/ lists the versions, and there is more than one from the first tag on.
    theme(guide, work / "theme", "../../", "index.html" if label == "dev" and before is None else "../../docs/index.html",
          "documents for " + label, commit, (guide / "SUMMARY.md").read_text(encoding="utf-8"))
    mdbook(src, out, "BigBrotr %s documents" % label, mdbook_bin)
    beside(out, guide)
    for page in src.rglob("*.md"):
        path = page.relative_to(src)
        if path.parts[0] != "assets":
            (out / path).write_text(plain(page.read_text(encoding="utf-8")), encoding="utf-8")


def git(root, *args):
    return subprocess.run(["git", "-C", str(root), *args], capture_output=True, text=True, check=True).stdout


def tree_of(root, tag, dst):
    """The whole tree of a tag, from the local repository (no network): only the guide.py of the tag knows which files
    it reads."""
    dst.mkdir(parents=True)
    archive = subprocess.run(["git", "-C", str(root), "archive", "--format=tar", tag], capture_output=True,
                             check=True).stdout
    subprocess.run(["tar", "-x", "-C", str(dst)], input=archive, check=True)
    return dst


TAG_BOOK = """
import sys
from pathlib import Path
root, binary, out, work = map(Path, sys.argv[1:5])
label, commit, mdbook_bin, before = sys.argv[5:]
sys.path.insert(0, str(root / "docs/guide"))
import guide
guide.build_book(root, binary, out, label, commit, work, mdbook_bin, Path(before) if before else None)
"""


def tag_book(tree, binary, out, label, commit, work, mdbook_bin, before):
    """The documents of a tag, built by the guide.py of its own tree: the commands of the binary and what they print
    change between versions, and that file is the one that fits the binary of the tag. A process of its own, so no
    module of this tree takes the place of one of the tag, and without the environment of the caller: in the site
    workflow it holds a token."""
    r = subprocess.run([sys.executable, "-I", "-B", "-c", TAG_BOOK, *map(str, (tree, binary, out, work)), label, commit,
                        mdbook_bin, str(before or "")], stderr=subprocess.PIPE, text=True, env=clean_env())
    if r.returncode != 0:
        raise SystemExit("build: the guide.py of the tag failed for /docs/%s/:\n%s" % (label, r.stderr.strip()))


def has_guide(root, tag):
    """The tree of the tag has docs/guide/: a tag from before the site has no documents to build."""
    return subprocess.run(["git", "-C", str(root), "cat-file", "-e", tag + ":docs/guide"],
                          capture_output=True).returncode == 0


TAG = re.compile(r"v(\d+)\.(\d+)\.(\d+)")


def number(tag):
    """The version of a tag, as it is compared: 0.10.0 comes after 0.9.1."""
    m = TAG.fullmatch(tag)
    if not m:
        raise SystemExit("build: %s is not a tag vX.Y.Z" % tag)
    return tuple(map(int, m.groups()))


def tag_version(tag):
    """The version of the documents of a tag: a patch release takes the place of the one before it."""
    return "%d.%d" % number(tag)[:2]


def build(out, binary, tags, mdbook_bin, root=ROOT, url=URL, released=()):
    """The whole site in out: the pages of front.py, /docs/dev/, /docs/X.Y/ for each tag, and /install from the newest of
    `released`, the tags whose release is public: before that its image is not there to download."""
    import front  # beside this file; the book of a tag needs none of it
    out = Path(out).resolve()
    # The folder is replaced: refuse one that holds the repository or that is not a site of an earlier build.
    if out == root or out in root.parents or (out.exists() and any(out.iterdir()) and not (out / "docs/dev/index.html").is_file()):
        raise SystemExit("build: %s is not empty and holds no earlier site: give a new folder" % out)
    commit = git(root, "rev-parse", "--short=12", "HEAD").strip()
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="guide-", dir=out.parent) as tmp:
        tmp = Path(tmp)
        # Built beside OUT and moved at the end: a failed build leaves the earlier site whole.
        site = tmp / "out"
        tags = sorted(tags, key=lambda t: number(t[0]))
        # The documents of a version are those of its newest patch.
        books = {tag_version(tag): (tag, tag_binary) for tag, tag_binary in tags if has_guide(root, tag)}
        versions = [*reversed(books)]
        newest = max(released, key=number, default=None)
        front.build(root, site, commit, tmp / "site", mdbook_bin, url, versions, bool(newest))
        built = [(number(tag), tag_binary) for tag, tag_binary in tags]
        known = [number(tag) for tag in git(root, "tag", "-l", "v*").split() if TAG.fullmatch(tag)]

        def before(version):
            """The binary of the newest tag before the version; a path with no file where the build got none of them."""
            earlier = [b for v, b in built if v < version]
            return earlier[-1] if earlier else tmp / "no-binary" if any(v < version for v in known) else None

        build_book(root, binary, site / "docs/dev", "dev", commit, tmp / "dev", mdbook_bin, before((float("inf"),)))
        for tag, _ in tags:
            if not has_guide(root, tag):
                print("build: %s has no docs/guide/: no /docs/%s/" % (tag, tag_version(tag)))
        for version, (tag, tag_binary) in books.items():
            tree = tree_of(root, tag, tmp / ("tree-" + version))
            tag_commit = git(root, "rev-parse", "--short=12", tag + "^{commit}").strip()
            tag_book(tree, tag_binary, site / "docs" / version, version, tag_commit, tmp / ("book-" + version),
                     mdbook_bin, before(number(tag)[:2]))
        if newest:
            script = subprocess.run(["git", "-C", str(root), "show", newest + ":deploy/install.sh"], capture_output=True, check=True)
            # GitHub Pages names the type of a file by its suffix: a browser shows only the second one.
            for name in ("install", "install.txt"):
                (site / name).write_bytes(script.stdout)
        # The binary names the documents of its version (https://bigbrotr.com/docs/0.1/backup): until the release of
        # that version, those of dev answer there.
        coming = workspace_version(root).rpartition(".")[0]
        if coming not in versions:
            shutil.copytree(site / "docs/dev", site / "docs" / coming)
        # A page that the newest release lacks counts in the version that brings it.
        front.for_machines(root, site, url, [*versions[:1], coming])
        dead = front.dead_links(site, url)
        if dead:
            raise SystemExit("build: links to nothing:\n" + "\n".join(dead))
        if out.exists():
            shutil.rmtree(out)
        site.rename(out)
    return out


def find(name, given, env):
    path = given or os.environ.get(env) or shutil.which(name)
    if not path or not Path(path).is_file():
        raise SystemExit("%s not found: give --%s PATH, set %s, or put %s on PATH" % (name, name.lower(), env, name))
    return Path(path).resolve()


def main_build(argv):
    p = argparse.ArgumentParser(prog="docs/guide/build", description="Build the documentation site into OUT.")
    p.add_argument("out", help="the output folder, replaced")
    p.add_argument("--bin", help="the bigbrotr binary of this tree (default: $BIGBROTR_BIN, else bigbrotr on PATH)")
    p.add_argument("--tag", action="append", default=[], metavar="vX.Y.Z=BIN",
                   help="also build /docs/X.Y/ from the tree of the tag and this binary of it; the newest patch wins (repeatable)")
    p.add_argument("--released", action="append", default=[], metavar="vX.Y.Z",
                   help="a --tag whose release is public: the newest one gives /install (repeatable)")
    p.add_argument("--mdbook", help="the mdBook binary (default: $MDBOOK, else mdbook on PATH)")
    p.add_argument("--url", default=URL, help="the address where the site will be (default: %(default)s)")
    a = p.parse_args(argv)
    binary = find("bigbrotr", a.bin, "BIGBROTR_BIN")
    mdbook_bin = str(find("mdbook", a.mdbook, "MDBOOK"))
    tags = []
    for t in a.tag:
        tag, _, path = t.partition("=")
        if not path or not Path(path).is_file():
            raise SystemExit("--tag %s: give the binary of the tag, as vX.Y.Z=BIN" % t)
        tags.append((tag, Path(path).resolve()))
    for tag in a.released:
        if tag not in dict(tags):
            raise SystemExit("--released %s: no --tag has that name" % tag)
    m = re.fullmatch(r"https?://([a-z0-9.-]+(?:/[A-Za-z0-9._/-]*)?)", a.url)
    if not m:
        raise SystemExit("--url %s: give the address of the site, as %s" % (a.url, URL))
    out = build(a.out, binary, tags, mdbook_bin, url="https://%s/" % m.group(1).rstrip("/"), released=a.released)
    print("site: %s" % out)


def main_check(argv):
    p = argparse.ArgumentParser(prog="docs/guide/check", description=check.__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("guide", nargs="?", default=str(GUIDE), help="the guide folder (default: docs/guide)")
    p.add_argument("--bin", help="also parse each bigbrotr command with this binary")
    p.add_argument("--run-image", metavar="IMAGE",
                   help="also run each <!-- test: docs --> block, page by page in a fresh folder, with ./bigbrotr "
                        "the image IMAGE (docker run), then each session <!-- test: run:<name> --> on an installation")
    p.add_argument("--run-bin", metavar="BIN", help="run the docs blocks with ./bigbrotr this binary, and no session")
    a = p.parse_args(argv)
    guide = Path(a.guide).resolve()
    errors = check(guide, ROOT, Path(a.bin).resolve() if a.bin else None)
    if not errors and (a.run_image or a.run_bin):
        errors = run_docs(guide, a.run_image, Path(a.run_bin).resolve() if a.run_bin else None)
    if not errors and a.run_image:
        import session  # beside this file; the build of the site needs none of it
        errors = session.run(session_commands(guide), a.run_image, ROOT)
    for e in errors:
        print(e, file=sys.stderr)
    if errors:
        print("docs/guide/check: %d error(s)" % len(errors), file=sys.stderr)
        return 1
    print("docs/guide/check: ok, %d pages" % len(pages(guide)))
    return 0


def run_docs(guide, image, binary):
    """Run each <!-- test: docs --> block: the blocks of one page in order, in one fresh folder where ./bigbrotr (also
    on PATH) runs the image or the binary. The first failing block of a page ends that page."""
    if image:
        wrapper = ('#!/bin/sh\nexec docker run --rm -i --user "$(id -u):$(id -g)" -v "$PWD:/install" -w /install '
                   '%s "$@"\n' % shlex.quote(image))
    else:
        wrapper = '#!/bin/sh\nexec %s "$@"\n' % shlex.quote(str(binary))
    errors = []
    for page in pages(guide):
        todo = [(n, commands(lang, body)) for n, lang, body, marker in blocks(page.read_text(encoding="utf-8"))
                if marker == "docs" and lang in ("sh", "console")]
        if not todo:
            continue
        with tempfile.TemporaryDirectory(prefix="guide-run-") as folder:
            (Path(folder) / "bigbrotr").write_text(wrapper, encoding="utf-8")
            (Path(folder) / "bigbrotr").chmod(0o755)
            # HOME stays: docker reads its configuration there.
            env = dict(clean_env(), PATH=folder + os.pathsep + os.environ.get("PATH", ""),
                       HOME=os.environ.get("HOME", "/nonexistent"))
            for n, cmds in todo:
                r = subprocess.run(["bash", "-e", "-o", "pipefail", "-c", "\n".join(cmds)], cwd=folder, env=env,
                                   capture_output=True, text=True)
                if r.returncode != 0:
                    errors.append("%s:%d: the block exited %d: %s" % (page.relative_to(guide), n, r.returncode,
                                                                      r.stderr.strip()[-2000:]))
                    break
    return errors
