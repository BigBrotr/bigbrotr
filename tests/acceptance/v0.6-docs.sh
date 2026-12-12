#!/bin/sh
# v0.6 exit, row 8 of docs/EXIT.md#v0.6: documentation and pages (docs/spec/web.md#demo, docs/spec/api.md#openapi).
# The instance of parts 1 and 2 is the staging stack (/work/staging, project bigbrotr-staging): its serve and the image
# of its `cli` service must be the build of the commit under test (label org.opencontainers.image.revision, lib.sh
# `same_build`, docs/spec/code.md#artefacts), else the script fails. Three parts; each must pass:
# 1. Every `$ curl` line of docs/spec/api.md of the commit under test (git show, not the working tree), run against a
#    real instance, validates against its schema (docs/spec/api.md#openapi): the staging serve (http://127.0.0.1:7070);
#    each request carries the `ops` token of the staging tokens file in an `authorization: Bearer` header (the
#    instance may run in `private` mode) and the example's own headers. Its HTTP status must be a response of the
#    operation in the instance's /openapi.json (its code or `default`), and its JSON body must validate against that
#    response's schema (JSON Schema 2020-12, python jsonschema). Ids in the examples need not exist: a documented 4xx
#    error with its schema passes. A 5xx fails: the instance did not serve the example. An elided example ("…") fails:
#    it does not run as written.
# 2. The demo snapshot made by `bigbrotr serve snapshot --out <dir>` on staging has 0 errors in the Nu HTML Checker
#    (vnu-jar $VNU_VERSION, offline, `--errors-only`) and 0 violations of the WCAG 2.2 A and AA rules in axe-core
#    (@axe-core/cli $AXE_VERSION in headless Chromium, tags wcag2a, wcag2aa, wcag21a, wcag21aa, wcag22aa) on every page.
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
AXE_VERSION=4.14.1
BASE=http://127.0.0.1:7070
STAGING=/work/staging
work=$(mktemp -d "${TMPDIR:-/tmp}/acc-v06-docs.XXXXXX")
# shellcheck disable=SC2086 # c is a list of container names
cleanup() { [ -z "${c:-}" ] || docker rm -f $c > /dev/null 2>&1 || true; rm -rf "$work"; }
trap cleanup EXIT

# The staging stack runs the build of the commit under test.
need docker "docker compose" git jq
s=$(sha)
[ -f "$STAGING/compose.yaml" ] || acc_fail "no staging install in $STAGING"
(export COMPOSE_PROJECT_NAME=bigbrotr-staging; same_build "$STAGING" serve) || exit 1
cli_img=$(cd "$STAGING" && docker compose -p bigbrotr-staging --profile '*' config --format json 2> /dev/null | jq -r '.services.cli.image // empty')
[ -n "$cli_img" ] || acc_fail "the staging compose.yaml has no cli service with an image"
r=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$cli_img" 2> /dev/null || true)
[ "$r" = "$s" ] || acc_fail "the cli image of staging ($cli_img) is the build of '${r:-no revision label}', not of the commit under test $s"

# 1. The documentation examples against the staging instance.
need curl uv
git show "$s:docs/spec/api.md" > "$work/api.md" || acc_fail "no docs/spec/api.md in $s"
ops=$(awk '$1 == "ops" { print $2 }' "$STAGING/secrets/serve_tokens" 2> /dev/null || true)
[ -n "$ops" ] || acc_fail "no ops token in $STAGING/secrets/serve_tokens: no staging instance to run the examples on"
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
        with urllib.request.urlopen(req, timeout=60) as r:
            code, body, ctype = r.status, r.read(), r.headers.get("content-type", "")
    except urllib.error.HTTPError as e:
        code, body, ctype = e.code, e.read(), e.headers.get("content-type", "")
    ran += 1
    if code >= 500:
        print(f"FAIL {where}: status {code}: the instance did not serve the example"); bad += 1; continue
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
print(f"examples: {len(examples)} in api.md, {ran} run, {bad} failed (elided: {elided or 'none'})")
sys.exit(1 if bad or ran == 0 else 0)
PY

# 2. The demo snapshot of staging: Nu HTML Checker and axe-core.
need java npx chromium chromedriver curl tar
rel=acc-v06-snapshot-$$
(cd "$STAGING" && docker compose -p bigbrotr-staging run --rm cli serve snapshot --out "$rel" > "$work/snapshot.log" 2>&1) \
  || { tail -n 20 "$work/snapshot.log" >&2; rm -rf "${STAGING:?}/$rel"; acc_fail "bigbrotr serve snapshot failed on staging"; }
mv "$STAGING/$rel" "$work/snapshot"
pages=$(find "$work/snapshot" -name '*.html' | sort)
[ -n "$pages" ] || acc_fail "the snapshot holds no HTML page"
echo "$ACC_NAME: the snapshot holds $(echo "$pages" | grep -c .) pages"
curl -fsSL "https://registry.npmjs.org/vnu-jar/-/vnu-jar-$VNU_VERSION.tgz" | tar -xz -C "$work" \
  || acc_fail "cannot fetch vnu-jar $VNU_VERSION"
java -jar "$work/package/build/dist/vnu.jar" --errors-only --skip-non-html "$work/snapshot" > "$work/vnu.log" 2>&1 \
  || { head -n 20 "$work/vnu.log" >&2; acc_fail "the Nu HTML Checker reports errors in the snapshot"; }
echo "$ACC_NAME: Nu HTML Checker: 0 errors"
echo "$pages" | while read -r p; do
  npx --yes "@axe-core/cli@$AXE_VERSION" "file://$p" --tags wcag2a,wcag2aa,wcag21a,wcag21aa,wcag22aa \
    --chromedriver-path "$(command -v chromedriver)" --chrome-path "$(command -v chromium)" --exit > "$work/axe.log" 2>&1 \
    || { tail -n 20 "$work/axe.log" >&2; echo "$p" > "$work/axe.failed"; break; }
done
[ ! -s "$work/axe.failed" ] || acc_fail "axe-core reports WCAG 2.2 A or AA violations on $(cat "$work/axe.failed")"
echo "$ACC_NAME: axe-core: 0 WCAG 2.2 A and AA violations"

# 3. Each image of the release compose.yaml starts for linux/arm64.
need gh git sha256sum docker
[ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ] \
  || acc_fail "arm64 emulation is not set up on this host (docker run --privileged --rm tonistiigi/binfmt --install arm64)"
# shellcheck disable=SC2119 # no argument: the CI artefact `candidate`
candidate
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
