#!/bin/sh
# v0.6 exit, row 8 of docs/EXIT.md#v0.6: documentation and pages (docs/spec/web.md#page-checkers, docs/spec/api.md#openapi).
# The instance of parts 1 and 2 is the staging stack (project bigbrotr-staging, install folder /data/staging/current,
# docs/EXIT.md#runs): its serve and the image of that service in its files must be the build of the commit under test (label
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
#    fails: it does not run as written. The URL must start with http://localhost:7070 (the instance of the examples),
#    which goes to the staging serve; the script runs only the curl options -s, -S, -i, -I (and their long names),
#    -H/--header and -d/--data/--data-raw; any other option or word fails the example, as it would not run as written.
#    The ops token goes to curl in a header file (-H @file), never on its command line.
# 2. Every kind of page that a visitor with no login gets from an instance in `public` mode (docs/spec/web.md#pages). The
#    staging instance may be private, so the script starts a second `serve` of the same build beside it, on the same data,
#    with `access = "public"` and a port of its own on this computer, and removes it at the end; while it runs, the row of serve in `status` of staging can be that of the second one. The event page is that of
#    a full kind 1 note of staging, picked by the script's own SQL, and the author page is that of its author. Each page
#    answers 200, to the browser too, and has 0 errors in the Nu HTML Checker (vnu-jar $VNU_VERSION, SHA-256 checked, offline, `--errors-only`)
#    and 0 violations of the WCAG 2.2 A and AA rules in axe-core (engine axe-core $AXE_CORE_VERSION, SHA-256 checked, run
#    by @axe-core/cli $AXE_VERSION in headless Chromium, tags wcag2a, wcag2aa, wcag21a, wcag21aa, wcag22aa).
# 3. Each image of the release compose.yaml (the CI artefact `candidate` of the commit under test,
#    docs/spec/code.md#artefacts) starts for linux/arm64 under QEMU (binfmt) on this amd64 host: the pulled image has
#    a linux/arm64 variant (`docker image inspect --platform linux/arm64`); the BigBrotr image prints
#    `bigbrotr <version>`; ClickHouse answers `SELECT 1` and PostgreSQL `pg_isready`; every other image, run with its
#    own command, is still running after 15 s or has exited 0.
# Tools: curl, uv, docker, docker compose, gh, git, jq, sha256sum, java, python3, npx, chromium, chromedriver, tar.
set -eu
ACC_NAME=v0.6-docs
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
VNU_VERSION=26.12.9
VNU_SHA256=d035e0e95b96ff100859bd7604e5bb1f05700d7bc60ea86d92b2cf46c6956e21
AXE_VERSION=4.14.1
AXE_CORE_VERSION=4.14.1
AXE_CORE_SHA256=e6b0ce02b84d892e2e33e403485e7f3d6c29e2be6df65daf44d89ba564139745
STAGING=/data/staging/current
# Every docker compose command of this script, and of the lib.sh helpers it calls, is on the staging project.
export COMPOSE_PROJECT_NAME=bigbrotr-staging
work=$(mktemp -d "${TMPDIR:-/tmp}/acc-v06-docs.XXXXXX")
# The names this script sets are never ones that the lib.sh functions set (lib.sh has no `local`): arm_c is the list of
# the arm64 test containers of part 3 and pub the public serve of part 2, the only containers that cleanup removes.
arm_c=""
pub=""
look=""
# shellcheck disable=SC2086 # arm_c is a list of container names
cleanup() {
  [ -z "$arm_c" ] || docker rm -f -v $arm_c > /dev/null 2>&1 || true
  [ -z "$pub" ] || docker rm -f -v "$pub" > /dev/null 2>&1 || true
  [ -z "$look" ] || kill "$look" 2> /dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# The staging stack runs the build of the commit under test.
need docker "docker compose" git jq gh sha256sum curl
commit=$(sha)
[ -f "$STAGING/compose.yaml" ] || acc_fail "no staging install in $STAGING"
same_build "$STAGING" serve || exit 1
serve_img=$(cd "$STAGING" && docker compose config --format json 2> /dev/null | jq -r '.services.serve.image // empty')
[ -n "$serve_img" ] || acc_fail "the staging compose.yaml has no serve service with an image"
serve_rev=$(docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$serve_img" 2> /dev/null || true)
[ "$serve_rev" = "$commit" ] || acc_fail "the serve image of the staging files ($serve_img) is the build of '${serve_rev:-no revision label}', not of the commit under test $commit"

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
# The header goes to curl in a file of the private work folder, not on its command line (/proc/<pid>/cmdline).
printf 'authorization: Bearer %s\n' "$ops" > "$work/ops.header"
st=$(curl -s --max-time 10 -o "$work/status.json" -w '%{http_code}' -H "@$work/ops.header" "$BASE/v1/status" || true)
[ "$st" = 200 ] || acc_fail "GET $BASE/v1/status with the ops token gives status '$st', want 200: the token is not accepted there"
ver=$(jq -r '.bigbrotr // empty' "$work/status.json" 2> /dev/null || true)
[ "$ver" = "$VERSION" ] || acc_fail "GET $BASE/v1/status gives version '${ver:-none}', want $VERSION of the candidate compose.yaml"

# 1. The documentation examples against the staging instance.
need uv
git show "$commit:docs/spec/api.md" > "$work/api.md" || acc_fail "no docs/spec/api.md in $commit"
curl -fs --max-time 10 -H "@$work/ops.header" "$BASE/openapi.json" -o "$work/openapi.json" \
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
    # The curl options this parser runs as curl would. Any other option, or a word that is not one URL, fails the
    # example: it would run with another method, body or output than the one written.
    url, headers, data, method, why = None, {"authorization": "Bearer " + ops}, [], "get", None
    j = 1
    while j < len(toks) and why is None:
        t = toks[j]
        if t in ("-H", "--header", "-d", "--data", "--data-raw") and j + 1 >= len(toks):
            why = f"option {t} has no value"
        elif t in ("-H", "--header"):
            if ":" not in toks[j + 1] or toks[j + 1].startswith("@"):
                why = f"header {toks[j + 1]!r} is not 'name: value'"
            else:
                k, v = toks[j + 1].split(":", 1)
                headers[k.strip().lower()] = v.strip().replace("$OPS", ops)
            j += 1
        elif t in ("-d", "--data", "--data-raw"):
            if t != "--data-raw" and toks[j + 1].startswith("@"):
                why = f"{t} {toks[j + 1]} reads a file"
            data.append(toks[j + 1])
            method = "post"
            j += 1
        elif t in ("-I", "--head"):
            method = "head"
        elif t in ("--silent", "--show-error", "--include"):
            pass
        elif re.fullmatch(r"-[sSiI]+", t):
            if "I" in t:
                method = "head"
        elif t.startswith("-"):
            why = f"curl option {t} is not handled by this script"
        elif url is None:
            url = t
        else:
            why = f"a second URL or an unknown word {t!r}"
        j += 1
    if why is None and url is None:
        why = "no URL"
    if why is None and not re.match(r"^http://localhost:7070(/|$)", url):
        why = f"the URL {url} is not on http://localhost:7070, the instance of api.md#openapi"
    if why is None and method == "head" and data:
        why = "both -I and a body"
    if why:
        print(f"FAIL api.md line {lineno}: {why}, so it does not run as written"); bad += 1
        continue
    data = "&".join(data).encode() if data else None
    url = base + url[len("http://localhost:7070"):]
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

# 2. Every kind of page as a visitor with no login gets it (web.md#page-checkers): Nu HTML Checker and axe-core.
need java python3 npx chromium chromedriver curl tar
row=$(ch "$STAGING" "SELECT lower(hex(id)), lower(hex(pubkey)) FROM bigbrotr.events WHERE kind = 1 AND level = 'full' LIMIT 1" 2> /dev/null || true)
ev=$(echo "$row" | cut -f1)
author=$(echo "$row" | cut -f2)
echo "$ev $author" | grep -Eqx '[0-9a-f]{64} [0-9a-f]{64}' || acc_fail "no full kind 1 event in bigbrotr.events of staging for the event page"
# The configuration of the running serve, with public access: every other key stays.
serve_c=$(cd "$STAGING" && docker compose ps -q serve | head -n 1)
conf=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/etc/bigbrotr/bigbrotr.toml"}}{{.Source}}{{end}}{{end}}' "$serve_c")
[ -f "$conf" ] || acc_fail "the serve of staging has no mounted bigbrotr.toml"
awk '/^\[/ { t = $0 } t ~ /^\[serve\]/ && /^[ \t]*access[ \t]*=/ { next } { print }
     /^\[serve\]/ { print "access = \"public\""; done = 1 } END { if (!done) print "\n[serve]\naccess = \"public\"" }' "$conf" > "$work/public.toml"
chmod 644 "$work/public.toml" # serve reads it as another user; the work folder stays closed: it holds the ops token
pub=acc-v06-public-$$
(cd "$STAGING" && docker compose run -d --no-deps --name "$pub" -p 127.0.0.1::7070 \
  -v "$work/public.toml:/etc/bigbrotr/bigbrotr.toml:ro" serve > "$work/public.log" 2>&1) \
  || { tail -n 20 "$work/public.log" >&2; acc_fail "the public serve does not start"; }
site=""
for _ in $(seq 30); do
  there=$(docker port "$pub" 7070 2> /dev/null | head -n 1)
  if [ -n "$there" ] && curl -fsS -m 5 -o /dev/null "http://$there/about" 2> /dev/null; then site=http://$there; break; fi
  sleep 1
done
[ -n "$site" ] || { docker logs "$pub" 2>&1 | tail -n 20 >&2; acc_fail "the public serve gives no page to a visitor with no login"; }
curl -fsS -m 20 -o "$work/relays.json" "$site/v1/relays?limit=2" || acc_fail "the public serve does not give its relay list"
relay=$(jq -r '.items[0].relay // empty' "$work/relays.json")
pair=$(jq -r '[.items[].relay | "r=" + @uri] | if length == 2 then join("&") else empty end' "$work/relays.json")
[ -n "$pair" ] || acc_fail "the relay list of staging has fewer than two relays"
# The page of an author has its address with the npub: the form in hex leads there.
author_page=$(curl -sS -m 20 -o /dev/null -w '%{redirect_url}' "$site/authors/$author" | sed "s|^$site||")
case $author_page in /authors/npub1*) ;; *) acc_fail "/authors/$author does not lead to the address with the npub" ;; esac
mkdir "$work/pages"
: > "$work/addresses"
asked=0
for path in / /relays "/relays?view=collection" "/relays/$(echo "$relay" | sed 's|://|/|')" "/relays/compare?$pair" /map /coverage "/events?kinds=1" \
  "/events/$ev" "$author_page" /kinds /kinds/1 /stats /stats/summary /stats/events /about /docs /docs/problems \
  /docs/methods /login; do
  asked=$((asked + 1))
  code=$(curl -sS -m 60 -o "$work/pages/$asked.html" -w '%{http_code}' "$site$path" || true)
  [ "$code" = 200 ] || acc_fail "$path answers $code to a visitor with no login, want 200"
  echo "$path" >> "$work/addresses"
done
echo "$ACC_NAME: $asked pages of a public instance answer 200, with the event $ev"
# The checkers, pinned: each npm tarball is checked against its SHA-256 before use.
fetch() { # fetch NAME URL SHA256: download into $work/NAME, check the SHA-256, unpack.
  curl -fsSL --max-time 300 -o "$work/$1.tgz" "$2" || acc_fail "cannot fetch $1 from $2"
  echo "$3  $work/$1.tgz" | sha256sum -c --status 2> /dev/null \
    || acc_fail "the SHA-256 of $2 is $(sha256sum "$work/$1.tgz" | cut -d' ' -f1), want $3"
  { mkdir -p "$work/$1" && tar -xzf "$work/$1.tgz" -C "$work/$1"; } || acc_fail "cannot unpack $2"
}
fetch vnu "https://registry.npmjs.org/vnu-jar/-/vnu-jar-$VNU_VERSION.tgz" "$VNU_SHA256"
fetch axe "https://registry.npmjs.org/axe-core/-/axe-core-$AXE_CORE_VERSION.tgz" "$AXE_CORE_SHA256"
java -jar "$work/vnu/package/build/dist/vnu.jar" --errors-only "$work/pages" > "$work/vnu.log" 2>&1 \
  || { head -n 20 "$work/vnu.log" >&2; cat -n "$work/addresses" >&2; acc_fail "the Nu HTML Checker reports errors (N.html is line N of the list)"; }
echo "$ACC_NAME: Nu HTML Checker $VNU_VERSION: 0 errors"
# axe loads each page again and does not look at the status: an error page has no violation. So its browser asks through a
# small relay on this computer, which writes down each answer that is not 200, also a redirect, and each missing one.
cat > "$work/look.py" << 'PY'
import http.client, http.server, sys, urllib.error, urllib.request
site, port_file, bad = sys.argv[1:]
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None
ask = urllib.request.build_opener(NoRedirect).open
class Look(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        asked = urllib.request.Request(site + self.path, headers={k: v for k, v in self.headers.items() if k.lower() in ("accept", "accept-language")})
        try:
            try:
                got = ask(asked, timeout=60)
            except urllib.error.HTTPError as e:
                got = e
            body = got.read()
        except (OSError, http.client.HTTPException) as e:
            self.note(f"no whole answer ({type(e).__name__})")
            self.send_error(502)
            return
        if got.status != 200:
            self.note(got.status)
        self.send_response(got.status)
        for k, v in got.headers.items():
            if k.lower() not in ("connection", "content-length", "date", "server", "transfer-encoding"):
                self.send_header(k, v)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def note(self, what):
        with open(bad, "a") as f:
            f.write(f"{what} {self.path}\n")
    def log_message(self, *_):
        pass
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Look)
with open(port_file, "w") as f:
    f.write(str(server.server_port))
server.serve_forever()
PY
: > "$work/not200"
python3 "$work/look.py" "$site" "$work/look.port" "$work/not200" &
look=$!
for _ in $(seq 20); do [ -s "$work/look.port" ] && break; sleep 0.5; done
[ -s "$work/look.port" ] || acc_fail "the relay between the browser and the public serve does not start"
# @axe-core/cli runs the pinned engine file (--axe-source), and its first line names the engine version it runs.
while read -r p; do
  npx --yes "@axe-core/cli@$AXE_VERSION" "http://127.0.0.1:$(cat "$work/look.port")$p" --axe-source "$work/axe/package/axe.js" \
    --tags wcag2a,wcag2aa,wcag21a,wcag21aa,wcag22aa \
    --chromedriver-path "$(command -v chromedriver)" --chrome-path "$(command -v chromium)" --exit < /dev/null > "$work/axe.log" 2>&1 \
    || { tail -n 20 "$work/axe.log" >&2; echo "violations or a browser error on $p" > "$work/axe.failed"; break; }
  grep -qF "Running axe-core $AXE_CORE_VERSION " "$work/axe.log" \
    || { head -n 5 "$work/axe.log" >&2; echo "an engine other than axe-core $AXE_CORE_VERSION ran on $p" > "$work/axe.failed"; break; }
  [ ! -s "$work/not200" ] || { echo "the browser did not get $p whole: $(head -n 1 "$work/not200")" > "$work/axe.failed"; break; }
done < "$work/addresses"
[ ! -s "$work/axe.failed" ] || acc_fail "axe-core: $(cat "$work/axe.failed")"
echo "$ACC_NAME: axe-core $AXE_CORE_VERSION: 0 WCAG 2.2 A and AA violations"

# 3. Each image of the release compose.yaml (the candidate of the precheck) starts for linux/arm64.
[ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ] \
  || acc_fail "arm64 emulation is not set up on this host (docker run --privileged --rm tonistiigi/binfmt --install arm64)"
images=$(sed -n 's/^ *image: *\([^ #]*\).*/\1/p' "$CANDIDATE/compose.yaml" | sort -u)
[ -n "$images" ] || acc_fail "the compose.yaml of the build names no image"
for img in $images; do
  docker pull -q --platform linux/arm64 "$img" > /dev/null 2>&1 || acc_fail "the image $img has no linux/arm64 variant"
  arch=$(docker image inspect --platform linux/arm64 --format '{{.Os}}/{{.Architecture}}' "$img" 2> /dev/null || true)
  [ "$arch" = linux/arm64 ] || acc_fail "the image $img has no local linux/arm64 variant after the pull (got '${arch:-none}')"
  arm_name=acc-v06-arm64-$$-$(echo "$img" | cksum | cut -d' ' -f1)
  case $img in
    "$IMAGE")
      arm_out=$(docker run --rm --platform linux/arm64 "$img" --version 2> "$work/arm64.log") \
        || { tail -n 5 "$work/arm64.log" >&2; acc_fail "the arm64 image $img does not start"; }
      # a build that is not a release adds "+" and the first 7 digits of its commit; VERSION is the version alone
      printf '%s\n' "$arm_out" | cut -d' ' -f1,2 | grep -Eqx "bigbrotr $(printf %s "$VERSION" | sed 's/\./\\./g')(\+[0-9a-f]{7})?" || acc_fail "the arm64 image $img prints '$arm_out', want 'bigbrotr $VERSION'" ;;
    clickhouse/*)
      arm_c="$arm_c $arm_name"
      docker run -d --platform linux/arm64 --name "$arm_name" "$img" > /dev/null || acc_fail "the arm64 image $img does not start"
      tries=0; until docker exec "$arm_name" clickhouse-client -q 'SELECT 1' > /dev/null 2>&1; do
        tries=$((tries + 1)); [ $tries -lt 100 ] || acc_fail "the arm64 image $img does not answer SELECT 1 in 300 s"; sleep 3; done ;;
    postgres:*)
      arm_c="$arm_c $arm_name"
      docker run -d --platform linux/arm64 --name "$arm_name" -e POSTGRES_PASSWORD=acceptance "$img" > /dev/null || acc_fail "the arm64 image $img does not start"
      tries=0; until docker exec "$arm_name" pg_isready -q > /dev/null 2>&1; do
        tries=$((tries + 1)); [ $tries -lt 100 ] || acc_fail "the arm64 image $img does not answer pg_isready in 300 s"; sleep 3; done ;;
    *)
      arm_c="$arm_c $arm_name"
      docker run -d --platform linux/arm64 --name "$arm_name" "$img" > /dev/null || acc_fail "the arm64 image $img does not start"
      sleep 15
      st=$(docker inspect --format '{{.State.Status}} {{.State.ExitCode}}' "$arm_name")
      case $st in "running "*|"exited 0") ;; *) docker logs --tail 5 "$arm_name" >&2 || true; acc_fail "the arm64 image $img is '$st' after 15 s" ;; esac ;;
  esac
  echo "$ACC_NAME: arm64: $img starts"
done
echo "$ACC_NAME: every api.md example validates, every page of a public instance has 0 Nu errors and 0 axe violations, every image starts for arm64"
