#!/bin/sh
# v0.6 exit, row 8 of docs/EXIT.md#v0.6: documentation and pages (docs/spec/web.md#demo, docs/spec/api.md#openapi).
# The instance of parts 1 and 2 is the staging stack (project bigbrotr-staging, install folder /work/staging/current,
# docs/EXIT.md#runs): its serve and the image of its `cli` service must be the build of the commit under test (label
# org.opencontainers.image.revision, lib.sh `same_build`, docs/spec/code.md#artefacts), else the script fails.
# Precheck: the address of serve is the one that `docker compose port serve 7070` gives in the staging folder, and
# `GET /v1/status` there with the `ops` token gives 200 and its field `bigbrotr` equals the version of the candidate
# compose.yaml (so the token is accepted and the examples run on the build under test). Three parts; each must pass:
# 1. Every `$ curl` line of docs/spec/api.md of the commit under test (git show, not the working tree), run against
#    the staging serve with the `ops` token of the staging tokens file in an `authorization: Bearer` header (the
#    instance may run in `private` mode) and the example's own headers, as written: no redirect is followed. Its HTTP
#    status must be a response of the operation in the instance's /openapi.json (its code, its range such as `4XX`, or
#    `default`), and not 401, 403 or any 5xx (the instance did not serve the example). When that response documents
#    a body, the JSON body must validate against its schema (JSON Schema 2020-12, python jsonschema); an empty body
#    fails. Ids in the examples need not exist: a documented 4xx error with its schema passes. An elided example ("…")
#    fails: it does not run as written.
# 2. The demo snapshot made by `bigbrotr serve snapshot --out <dir> --event <id>` on staging (the example event: a full
#    kind 1 note of staging, picked by the script's own SQL) holds each page kind of web.md#demo (home, relay list, a
#    relay page, coverage, statistics with a question page, the page of the example event) and has 0 errors in the Nu
#    HTML Checker (vnu-jar $VNU_VERSION, SHA-256 checked, offline, `--errors-only`) and 0 violations of the WCAG 2.2 A
#    and AA rules in axe-core (engine axe-core $AXE_CORE_VERSION, SHA-256 checked, run by @axe-core/cli $AXE_VERSION in
#    headless Chromium, tags wcag2a, wcag2aa, wcag21a, wcag21aa, wcag22aa) on every page.
# 3. Each image of the release compose.yaml (the CI artefact `candidate` of the commit under test,
#    docs/spec/code.md#artefacts) starts for linux/arm64 under QEMU (binfmt) on this amd64 host: the pulled image has
#    a linux/arm64 variant (`docker image inspect --platform linux/arm64`); the BigBrotr image prints
#    `bigbrotr <version>`; ClickHouse answers `SELECT 1` and PostgreSQL `pg_isready`; every other image, run with its
#    own command, is still running after 15 s or has exited 0.
# Tools: curl, uv, docker, docker compose, gh, git, jq, sha256sum, java, npx, chromium, chromedriver, tar.
set -eu
ACC_NAME=v0.6-docs
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
VNU_VERSION=26.12.9
VNU_SHA256=d035e0e95b96ff100859bd7604e5bb1f05700d7bc60ea86d92b2cf46c6956e21
AXE_VERSION=4.14.1
AXE_CORE_VERSION=4.14.1
AXE_CORE_SHA256=e6b0ce02b84d892e2e33e403485e7f3d6c29e2be6df65daf44d89ba564139745
STAGING=/work/staging/current
# Every docker compose command of this script, and of the lib.sh helpers it calls, is on the staging project.
export COMPOSE_PROJECT_NAME=bigbrotr-staging
work=$(mktemp -d "${TMPDIR:-/tmp}/acc-v06-docs.XXXXXX")
# shellcheck disable=SC2086 # c is a list of container names
cleanup() { [ -z "${c:-}" ] || docker rm -f -v $c > /dev/null 2>&1 || true; rm -rf "$work"; }
trap cleanup EXIT

# The staging stack runs the build of the commit under test.
need docker "docker compose" git jq gh sha256sum curl
s=$(sha)
[ -f "$STAGING/compose.yaml" ] || acc_fail "no staging install in $STAGING"
same_build "$STAGING" serve || exit 1
cli_img=$(cd "$STAGING" && docker compose -p bigbrotr-staging --profile '*' config --format json 2> /dev/null | jq -r '.services.cli.image // empty')
[ -n "$cli_img" ] || acc_fail "the staging compose.yaml has no cli service with an image"
r=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$cli_img" 2> /dev/null || true)
[ "$r" = "$s" ] || acc_fail "the cli image of staging ($cli_img) is the build of '${r:-no revision label}', not of the commit under test $s"

# Precheck: the address of the staging serve, the ops token accepted there, the version of the candidate.
# shellcheck disable=SC2119 # no argument: the CI artefact `candidate`
candidate
addr=$(cd "$STAGING" && docker compose -p bigbrotr-staging port serve 7070 2> /dev/null | head -n 1)
case $addr in
  0.0.0.0:*) addr=127.0.0.1:${addr##*:} ;;
  "[::]:"*) addr="[::1]:${addr##*:}" ;;
  "") acc_fail "serve of staging publishes no port for 7070 (docker compose port serve 7070 in $STAGING)" ;;
esac
BASE=http://$addr
ops=$(awk '$1 == "ops" { print $2 }' "$STAGING/secrets/serve_tokens" 2> /dev/null || true)
[ -n "$ops" ] || acc_fail "no ops token in $STAGING/secrets/serve_tokens: no staging instance to run the examples on"
st=$(curl -s --max-time 10 -o "$work/status.json" -w '%{http_code}' -H "authorization: Bearer $ops" "$BASE/v1/status" || true)
[ "$st" = 200 ] || acc_fail "GET $BASE/v1/status with the ops token gives status '$st', want 200: the token is not accepted there"
v=$(jq -r '.bigbrotr // empty' "$work/status.json" 2> /dev/null || true)
[ "$v" = "$VERSION" ] || acc_fail "GET $BASE/v1/status gives version '${v:-none}', want $VERSION of the candidate compose.yaml"

# 1. The documentation examples against the staging instance.
need uv
git show "$s:docs/spec/api.md" > "$work/api.md" || acc_fail "no docs/spec/api.md in $s"
curl -fs --max-time 10 -H "authorization: Bearer $ops" "$BASE/openapi.json" -o "$work/openapi.json" \
  || acc_fail "no /openapi.json at $BASE: serve does not run on staging, so the examples have no instance"
OPS=$ops BASE=$BASE uv run --no-project --quiet --with 'jsonschema==4.26.0' python3 - "$work/api.md" "$work/openapi.json" <<'PY' \
  || acc_fail "a documentation example of api.md does not validate against its schema"
import json, os, re, shlex, sys, urllib.error, urllib.parse, urllib.request
from jsonschema import Draft202012Validator
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012

doc, spec_path = sys.argv[1], sys.argv[2]
spec = json.load(open(spec_path))
base, ops = os.environ["BASE"], os.environ["OPS"]
registry = Registry().with_resource("urn:openapi", Resource(contents=spec, specification=DRAFT202012))

# curl as written follows no redirect: a 3xx is the status of the example.
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None
opener = urllib.request.build_opener(NoRedirect)

# The examples: every line of api.md that starts with "$ curl", with its continuation lines (docs/spec/api.md#openapi).
examples, lines, i = [], open(doc).read().splitlines(), 0
while i < len(lines):
    line = lines[i]
    if line.startswith("$ curl "):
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
        print(f"FAIL api.md line {lineno}: the example is elided, so it does not run as written"); bad += 1; elided.append(lineno)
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
        with opener.open(req, timeout=60) as r:
            code, body, ctype = r.status, r.read(), r.headers.get("content-type", "")
    except urllib.error.HTTPError as e:
        code, body, ctype = e.code, e.read(), e.headers.get("content-type", "")
    ran += 1
    if code >= 500 or code in (401, 403):
        print(f"FAIL {where}: status {code}: the instance did not serve the example"); bad += 1; continue
    op = spec["paths"][tpl][method if method != "head" else "get"]
    responses = op.get("responses", {})
    key = next((k for k in (str(code), str(code)[0] + "XX", "default") if k in responses), None)
    if key is None:
        print(f"FAIL {where}: status {code} is not documented"); bad += 1; continue
    content = resolve(responses[key]).get("content", {})
    if method == "head" or not content:
        print(f"ok   {where}: {code}"); continue
    if not body:
        print(f"FAIL {where}: {code} has an empty body, the response documents one"); bad += 1; continue
    mt = ctype.split(";")[0].strip()
    if mt not in content:
        print(f"FAIL {where}: content type {mt or 'none'} is not documented for {code}"); bad += 1; continue
    resp_ref = "urn:openapi#/" + ptr("paths", tpl, method, "responses", key)
    if "$ref" in responses[key]:
        resp_ref = "urn:openapi#" + responses[key]["$ref"][1:]
    schema = {"$ref": resp_ref + "/" + ptr("content", mt, "schema")}
    try:
        doc_body = json.loads(body)
    except ValueError as e:
        print(f"FAIL {where}: {code} body is not JSON: {str(e)[:200]}"); bad += 1; continue
    errors = list(Draft202012Validator(schema, registry=registry).iter_errors(doc_body))
    if errors:
        print(f"FAIL {where}: {code} body does not validate: {errors[0].message[:200]}"); bad += 1
    else:
        print(f"ok   {where}: {code}, valid")
print(f"examples: {len(examples)} in api.md, {ran} run, {bad} failed (elided: {elided or 'none'})")
sys.exit(1 if bad or ran == 0 else 0)
PY

# 2. The demo snapshot of staging, with its example event (web.md#demo): Nu HTML Checker and axe-core.
need java npx chromium chromedriver curl tar
# The example event: no spec names the event of the project test key, so the script picks one full kind 1 note of
# staging with its own SQL. Its page shows the author's write relays and the presence line.
ev=$(ch "$STAGING" "SELECT lower(hex(id)) FROM bigbrotr.events WHERE kind = 1 AND level = 'full' LIMIT 1" 2> /dev/null || true)
echo "$ev" | grep -Eqx '[0-9a-f]{64}' || acc_fail "no full kind 1 event in bigbrotr.events of staging to use as the example event of the snapshot"
rel=acc-v06-snapshot-$$
(cd "$STAGING" && docker compose -p bigbrotr-staging run --rm cli serve snapshot --out "$rel" --event "$ev" > "$work/snapshot.log" 2>&1) \
  || { tail -n 20 "$work/snapshot.log" >&2; rm -rf "${STAGING:?}/$rel"; acc_fail "bigbrotr serve snapshot --event $ev failed on staging"; }
mv "$STAGING/$rel" "$work/snapshot"
snap=$work/snapshot
# Each page kind of web.md#demo is in the snapshot: a route R is the file R.html or R/index.html.
has_page() { [ -f "$snap/$1.html" ] || [ -f "$snap/$1/index.html" ]; }
missing=""
[ -f "$snap/index.html" ] || missing="$missing home (index.html),"
has_page relays || missing="$missing relay list (relays),"
[ -n "$(find "$snap/relays" -mindepth 2 -name '*.html' 2> /dev/null | head -n 1)" ] || missing="$missing a relay page (relays/<scheme>/<host>),"
has_page coverage || missing="$missing coverage,"
has_page stats || missing="$missing statistics (stats),"
[ -n "$(find "$snap/stats" -mindepth 1 -name '*.html' ! -path "$snap/stats/index.html" 2> /dev/null | head -n 1)" ] \
  || missing="$missing a statistics question page (stats/<question>),"
has_page "events/$ev" || missing="$missing the page of the example event (events/$ev),"
[ -z "$missing" ] || acc_fail "the snapshot lacks page kinds of web.md#demo:${missing%,}"
pages=$(find "$snap" -name '*.html' | sort)
echo "$ACC_NAME: the snapshot holds $(echo "$pages" | grep -c .) pages, every page kind and the example event $ev"
# The checkers, pinned: each npm tarball is checked against its SHA-256 before use.
fetch() { # fetch NAME URL SHA256: download into $work/NAME, check the SHA-256, unpack.
  curl -fsSL --max-time 300 -o "$work/$1.tgz" "$2" || acc_fail "cannot fetch $1 from $2"
  echo "$3  $work/$1.tgz" | sha256sum -c --status 2> /dev/null \
    || acc_fail "the SHA-256 of $2 is $(sha256sum "$work/$1.tgz" | cut -d' ' -f1), want $3"
  { mkdir -p "$work/$1" && tar -xzf "$work/$1.tgz" -C "$work/$1"; } || acc_fail "cannot unpack $2"
}
fetch vnu "https://registry.npmjs.org/vnu-jar/-/vnu-jar-$VNU_VERSION.tgz" "$VNU_SHA256"
fetch axe "https://registry.npmjs.org/axe-core/-/axe-core-$AXE_CORE_VERSION.tgz" "$AXE_CORE_SHA256"
java -jar "$work/vnu/package/build/dist/vnu.jar" --errors-only --skip-non-html "$snap" > "$work/vnu.log" 2>&1 \
  || { head -n 20 "$work/vnu.log" >&2; acc_fail "the Nu HTML Checker reports errors in the snapshot"; }
echo "$ACC_NAME: Nu HTML Checker $VNU_VERSION: 0 errors"
# @axe-core/cli runs the pinned engine file (--axe-source), and its first line names the engine version it runs.
echo "$pages" | while read -r p; do
  npx --yes "@axe-core/cli@$AXE_VERSION" "file://$p" --axe-source "$work/axe/package/axe.js" \
    --tags wcag2a,wcag2aa,wcag21a,wcag21aa,wcag22aa \
    --chromedriver-path "$(command -v chromedriver)" --chrome-path "$(command -v chromium)" --exit > "$work/axe.log" 2>&1 \
    || { tail -n 20 "$work/axe.log" >&2; echo "violations or a browser error on $p" > "$work/axe.failed"; break; }
  grep -qF "Running axe-core $AXE_CORE_VERSION " "$work/axe.log" \
    || { head -n 5 "$work/axe.log" >&2; echo "an engine other than axe-core $AXE_CORE_VERSION ran on $p" > "$work/axe.failed"; break; }
done
[ ! -s "$work/axe.failed" ] || acc_fail "axe-core: $(cat "$work/axe.failed")"
echo "$ACC_NAME: axe-core $AXE_CORE_VERSION: 0 WCAG 2.2 A and AA violations"

# 3. Each image of the release compose.yaml (the candidate of the precheck) starts for linux/arm64.
[ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ] \
  || acc_fail "arm64 emulation is not set up on this host (docker run --privileged --rm tonistiigi/binfmt --install arm64)"
images=$(sed -n 's/^ *image: *\([^ #]*\).*/\1/p' "$CANDIDATE/compose.yaml" | sort -u)
[ -n "$images" ] || acc_fail "the compose.yaml of the build names no image"
c=""
for img in $images; do
  docker pull -q --platform linux/arm64 "$img" > /dev/null 2>&1 || acc_fail "the image $img has no linux/arm64 variant"
  arch=$(docker image inspect --platform linux/arm64 --format '{{.Os}}/{{.Architecture}}' "$img" 2> /dev/null || true)
  [ "$arch" = linux/arm64 ] || acc_fail "the image $img has no local linux/arm64 variant after the pull (got '${arch:-none}')"
  n=acc-v06-arm64-$$-$(echo "$img" | cksum | cut -d' ' -f1)
  case $img in
    "$IMAGE")
      got=$(docker run --rm --platform linux/arm64 "$img" --version 2> "$work/arm64.log") \
        || { tail -n 5 "$work/arm64.log" >&2; acc_fail "the arm64 image $img does not start"; }
      [ "$got" = "bigbrotr $VERSION" ] || acc_fail "the arm64 image $img prints '$got', want 'bigbrotr $VERSION'" ;;
    clickhouse/*)
      docker run -d --platform linux/arm64 --name "$n" "$img" > /dev/null || acc_fail "the arm64 image $img does not start"; c="$c $n"
      i=0; until docker exec "$n" clickhouse-client -q 'SELECT 1' > /dev/null 2>&1; do
        i=$((i + 1)); [ $i -lt 100 ] || acc_fail "the arm64 image $img does not answer SELECT 1 in 300 s"; sleep 3; done ;;
    postgres:*)
      docker run -d --platform linux/arm64 --name "$n" -e POSTGRES_PASSWORD=acceptance "$img" > /dev/null || acc_fail "the arm64 image $img does not start"; c="$c $n"
      i=0; until docker exec "$n" pg_isready -q > /dev/null 2>&1; do
        i=$((i + 1)); [ $i -lt 100 ] || acc_fail "the arm64 image $img does not answer pg_isready in 300 s"; sleep 3; done ;;
    *)
      docker run -d --platform linux/arm64 --name "$n" "$img" > /dev/null || acc_fail "the arm64 image $img does not start"; c="$c $n"
      sleep 15
      st=$(docker inspect --format '{{.State.Status}} {{.State.ExitCode}}' "$n")
      case $st in "running "*|"exited 0") ;; *) docker logs --tail 5 "$n" >&2 || true; acc_fail "the arm64 image $img is '$st' after 15 s" ;; esac ;;
  esac
  echo "$ACC_NAME: arm64: $img starts"
done
echo "$ACC_NAME: every api.md example validates, the snapshot has 0 Nu errors and 0 axe violations, every image starts for arm64"
