#!/bin/sh
# v0.6 exit, row 8 of docs/EXIT.md#v0.6: documentation and pages (docs/spec/web.md#demo, docs/spec/api.md#openapi).
# Three parts; each must pass:
# 1. Every documentation example against a real instance validates against its schema. The examples are the curl
#    commands of docs/spec/api.md (lines "$ curl ..."). The instance is the staging serve at BASE (default
#    http://127.0.0.1:7070); every request carries the `ops` token of the staging tokens file, and the example's own
#    headers. The schema is the instance's /openapi.json: each answer must have its status code documented on the
#    operation of its path (or `default`), and its JSON body must validate against the schema of that answer (JSON
#    Schema 2020-12, the dialect of OpenAPI 3.1, python jsonschema). An example whose URL or body is elided in the
#    documentation ("…") cannot run as written: the script lists it and does not count it.
# 2. The demo snapshot made by `bigbrotr serve snapshot --out <dir>` on staging has 0 errors in the Nu HTML Checker
#    (vnu-jar $VNU_VERSION, offline, `--errors-only`) and 0 violations of the WCAG 2.2 A and AA rules in axe-core
#    (@axe-core/cli $AXE_VERSION in headless Chromium, tags wcag2a, wcag2aa, wcag21a, wcag21aa, wcag22aa) on every page.
# 3. The arm64 images start: the linux/arm64 image of this build prints `bigbrotr <version>`, and the linux/arm64
#    images of clickhouse and postgres of its compose.yaml start and answer (`SELECT 1`, `pg_isready`). The build is a
#    candidate build (docs/spec/cli.md#upgrade): BUILD names the folder of its compose.yaml and SHA256SUMS; without it
#    the script downloads the artefacts of the green push run of ci.yml for the commit of HEAD. arm64 runs under QEMU
#    (binfmt) on this amd64 host.
# Tools: curl, uv (python jsonschema), docker, gh, sha256sum, java 11 or newer, node with npx, chromium and the
# chromedriver of the same major version.
set -eu
VNU_VERSION=26.12.9
AXE_VERSION=4.14.1
BASE=${BASE:-http://127.0.0.1:7070}
STAGING=${STAGING:-/work/staging}
name=v0.6-docs
fail() { echo "$name: $*" >&2; exit 1; }
tools() { for t in "$@"; do command -v "$t" > /dev/null 2>&1 || fail "the tool $t is not installed on this host: install it, then run again"; done; }
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
work=$(mktemp -d "${TMPDIR:-/tmp}/acc-v06-docs.XXXXXX")
trap 'rm -rf "$work"' EXIT

# 1. The documentation examples against the staging instance.
tools curl uv
curl -fs --max-time 10 "$BASE/openapi.json" -o "$work/openapi.json" 2> /dev/null \
  || curl -fs --max-time 10 -H "authorization: Bearer $(awk '$1 == "ops" { print $2 }' "$STAGING/secrets/serve_tokens" 2> /dev/null)" \
       "$BASE/openapi.json" -o "$work/openapi.json" \
  || fail "no /openapi.json at $BASE: serve does not run on staging, so the examples have no instance"
ops=$(awk '$1 == "ops" { print $2 }' "$STAGING/secrets/serve_tokens" 2> /dev/null || true)
[ -n "$ops" ] || fail "no ops token in $STAGING/secrets/serve_tokens"
OPS=$ops BASE=$BASE uv run --no-project --quiet --with 'jsonschema==4.26.0' python3 - docs/spec/api.md "$work/openapi.json" <<'PY' \
  || fail "a documentation example does not validate against its schema"
import json, os, re, shlex, sys, urllib.error, urllib.parse, urllib.request
from jsonschema import Draft202012Validator
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012

doc, spec_path = sys.argv[1], sys.argv[2]
spec = json.load(open(spec_path))
base, ops = os.environ["BASE"], os.environ["OPS"]
registry = Registry().with_resource("urn:openapi", Resource(contents=spec, specification=DRAFT202012))

# The examples: "$ curl ..." lines inside code blocks, with their continuation lines.
examples, lines, i, fence = [], open(doc).read().splitlines(), 0, False
while i < len(lines):
    line = lines[i]
    if line.startswith("```"):
        fence = not fence
    elif fence and line.startswith("$ curl "):
        cmd = line[2:]
        while cmd.endswith("\\") and i + 1 < len(lines):
            i += 1
            cmd = cmd[:-1] + " " + lines[i].strip()
        examples.append((i + 1, cmd))
    i += 1

def ptr(*parts):
    return "/".join(p.replace("~", "~0").replace("/", "~1") for p in parts)

def resolve(obj):
    while isinstance(obj, dict) and "$ref" in obj:
        node = spec
        for p in obj["$ref"].lstrip("#/").split("/"):
            node = node[p.replace("~1", "/").replace("~0", "~")]
        obj = node
    return obj

def operation(path, method):
    best = None
    for tpl, item in spec.get("paths", {}).items():
        for wild in ("[^/]+", ".+"):
            rx = "^" + re.sub(r"\\\{[^}]+\\\}", wild, re.escape(tpl)) + "$"
            if re.match(rx, path) and method in item:
                score = (wild == "[^/]+", len(re.sub(r"\{[^}]+\}", "", tpl)))
                if best is None or score > best[0]:
                    best = (score, tpl)
                break
    return best and best[1]

bad, ran, elided = 0, 0, []
for lineno, cmd in examples:
    if "…" in cmd:
        elided.append(lineno)
        continue
    toks = shlex.split(cmd)
    if "|" in toks:
        toks = toks[:toks.index("|")]
    url, headers, data, method = None, {"authorization": "Bearer " + ops}, None, "get"
    j = 1
    while j < len(toks):
        t = toks[j]
        if t in ("-H", "--header"):
            k, v = toks[j + 1].split(":", 1)
            headers[k.strip().lower()] = v.strip().replace("$OPS", ops)
            j += 1
        elif t in ("-d", "--data", "--data-raw"):
            data, method = toks[j + 1].encode(), "post"
            j += 1
        elif t.startswith("-") and not t.startswith("--"):
            if "I" in t:
                method = "head"
        elif t.startswith("http"):
            url = t
        j += 1
    url = re.sub(r"^https?://localhost:7070", base, url)
    path = urllib.parse.urlsplit(url).path
    tpl = operation(path, method if method != "head" else "get")
    where = f"api.md line {lineno}: {method.upper()} {path}"
    if not tpl:
        print(f"FAIL {where}: no operation of /openapi.json matches"); bad += 1; continue
    req = urllib.request.Request(url, data=data, headers=headers, method=method.upper())
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            code, body, ctype = r.status, r.read(), r.headers.get("content-type", "")
    except urllib.error.HTTPError as e:
        code, body, ctype = e.code, e.read(), e.headers.get("content-type", "")
    ran += 1
    op = spec["paths"][tpl][method if method != "head" else "get"]
    responses = op.get("responses", {})
    key = str(code) if str(code) in responses else ("default" if "default" in responses else None)
    if key is None:
        print(f"FAIL {where}: status {code} is not documented"); bad += 1; continue
    content = resolve(responses[key]).get("content", {})
    if method == "head" or not content or not body:
        print(f"ok   {where}: {code}"); continue
    mt = ctype.split(";")[0].strip()
    if mt not in content:
        print(f"FAIL {where}: content type {mt or 'none'} is not documented for {code}"); bad += 1; continue
    resp_ref = "urn:openapi#/" + ptr("paths", tpl, method, "responses", key)
    if "$ref" in responses[key]:
        resp_ref = "urn:openapi#" + responses[key]["$ref"][1:]
    schema = {"$ref": resp_ref + "/" + ptr("content", mt, "schema")}
    errors = list(Draft202012Validator(schema, registry=registry).iter_errors(json.loads(body)))
    if errors:
        print(f"FAIL {where}: {code} body does not validate: {errors[0].message[:200]}"); bad += 1
    else:
        print(f"ok   {where}: {code}, valid")
print(f"examples: {ran} run, {bad} failed; {len(elided)} elided in the documentation, not runnable: lines {elided}")
sys.exit(1 if bad or ran == 0 else 0)
PY

# 2. The demo snapshot of staging: Nu HTML Checker and axe-core.
tools docker java npx chromium chromedriver
[ -f "$STAGING/compose.yaml" ] || fail "no staging install in $STAGING"
rel=acc-v06-snapshot-$$
(cd "$STAGING" && docker compose -p bigbrotr-staging run --rm cli serve snapshot --out "$rel" > "$work/snapshot.log" 2>&1) \
  || { tail -n 20 "$work/snapshot.log" >&2; rm -rf "${STAGING:?}/$rel"; fail "bigbrotr serve snapshot failed on staging"; }
mv "$STAGING/$rel" "$work/snapshot"
pages=$(find "$work/snapshot" -name '*.html' | sort)
[ -n "$pages" ] || fail "the snapshot holds no HTML page"
echo "$name: the snapshot holds $(echo "$pages" | grep -c .) pages"
curl -fsSL "https://registry.npmjs.org/vnu-jar/-/vnu-jar-$VNU_VERSION.tgz" | tar -xz -C "$work" \
  || fail "cannot fetch vnu-jar $VNU_VERSION"
java -jar "$work/package/build/dist/vnu.jar" --errors-only --skip-non-html "$work/snapshot" > "$work/vnu.log" 2>&1 \
  || { head -n 20 "$work/vnu.log" >&2; fail "the Nu HTML Checker reports errors in the snapshot"; }
echo "$name: Nu HTML Checker: 0 errors"
echo "$pages" | while read -r p; do
  npx --yes "@axe-core/cli@$AXE_VERSION" "file://$p" --tags wcag2a,wcag2aa,wcag21a,wcag21aa,wcag22aa \
    --chromedriver-path "$(command -v chromedriver)" --chrome-path "$(command -v chromium)" --exit > "$work/axe.log" 2>&1 \
    || { tail -n 20 "$work/axe.log" >&2; echo "$p" > "$work/axe.failed"; break; }
done
[ ! -s "$work/axe.failed" ] || fail "axe-core reports WCAG 2.2 A or AA violations on $(cat "$work/axe.failed")"
echo "$name: axe-core: 0 WCAG 2.2 A and AA violations"

# 3. The arm64 images start.
tools gh sha256sum
[ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ] \
  || fail "arm64 emulation is not set up on this host (docker run --privileged --rm tonistiigi/binfmt --install arm64)"
build=${BUILD:-}
if [ -z "$build" ]; then
  sha=$(git rev-parse HEAD)
  run=$(gh run list --workflow ci.yml --event push --status success --commit "$sha" --limit 1 \
    --json databaseId --jq '.[0].databaseId // empty' 2> /dev/null || true)
  [ -n "$run" ] || fail "no green push run of ci.yml for $sha: the candidate build of this commit does not exist (BUILD names a folder)"
  gh run download "$run" -D "$work/artefacts" > /dev/null 2>&1 || fail "cannot download the artefacts of run $run"
  f=$(find "$work/artefacts" -name compose.yaml | head -n 1)
  [ -n "$f" ] || fail "run $run has no compose.yaml artefact: the candidate build does not exist yet"
  build=$(dirname "$f")
fi
(cd "$build" && grep ' compose.yaml$' SHA256SUMS | sha256sum -c --status -) || fail "compose.yaml of $build does not match its SHA256SUMS"
img() { sed -n "s/^ *image: *\($1[^ ]*\).*/\1/p" "$build/compose.yaml" | head -n 1; }
bbimg=$(img 'ghcr\.io\/bigbrotr\/bigbrotr'); chimg=$(img 'clickhouse\/clickhouse-server'); pgimg=$(img 'postgres')
{ [ -n "$bbimg" ] && [ -n "$chimg" ] && [ -n "$pgimg" ]; } || fail "compose.yaml of $build does not name the bigbrotr, clickhouse and postgres images"
got=$(docker run --rm --platform linux/arm64 "$bbimg" --version 2> "$work/arm64.log") || { tail -n 5 "$work/arm64.log" >&2; fail "the arm64 image $bbimg does not start"; }
[ "$got" = "bigbrotr $version" ] || fail "the arm64 image prints '$got', not 'bigbrotr $version'"
c=acc-v06-arm64-$$
docker run -d --rm --platform linux/arm64 --name "$c-ch" "$chimg" > /dev/null || fail "the arm64 image $chimg does not start"
docker run -d --rm --platform linux/arm64 --name "$c-pg" -e POSTGRES_PASSWORD=acceptance "$pgimg" > /dev/null \
  || { docker rm -f "$c-ch" > /dev/null 2>&1; fail "the arm64 image $pgimg does not start"; }
trap 'docker rm -f "$c-ch" "$c-pg" > /dev/null 2>&1; rm -rf "$work"' EXIT
n=0
until docker exec "$c-ch" clickhouse-client -q 'SELECT 1' > /dev/null 2>&1 && docker exec "$c-pg" pg_isready -q > /dev/null 2>&1; do
  n=$((n + 1)); [ $n -lt 100 ] || fail "the arm64 clickhouse or postgres does not answer in 300 s"; sleep 3
done
echo "$name: arm64: $bbimg prints bigbrotr $version; clickhouse and postgres start and answer"
