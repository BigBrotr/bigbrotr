#!/bin/sh
# Does a visitor get the pages, does the documentation run as written, and does going public work by the page? Parts 1 and
# 2 read a stack that has a record of days, because a question of the statistics has no answer in a new installation:
#   sh tests/acceptance/pages.sh [FOLDER]   FOLDER is its install folder (default: staging); nothing is written there
# 1. every `$ curl` line of docs/spec/api.md, as written, with the ops token: a documented status, not 401, 403 or 5xx, and a
#    body that validates against the schema of /openapi.json (JSON Schema 2020-12). An id need not exist: a documented 404 passes.
#    An example with an elision, another option of curl, or another host fails: it does not run as written.
# 2. every kind of page that a visitor with no login gets (docs/spec/web.md#pages), from a second `serve` of the same build with
#    `access = "public"`, beside the first for the time of the script: status 200, in the browser too, 0 errors of the Nu
#    HTML Checker and 0 violations of the WCAG 2.2 A and AA rules by axe-core in headless Chromium.
# 3. a new installation goes public by the steps of docs/spec/deploy.md#public, with the internal CA of Caddy: `config check`
#    ends with 0, the stack starts, and through the proxy `/` gives 200 and `/v1/status` 401.
# Tools: docker, docker compose, gh, git, jq, sha256sum, curl, uv, java, python3, npx, chromium, chromedriver, tar.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq sha256sum curl uv java python3 npx chromium chromedriver tar
VNU_VERSION=26.12.9
VNU_SHA256=d035e0e95b96ff100859bd7604e5bb1f05700d7bc60ea86d92b2cf46c6956e21
AXE_VERSION=4.14.1
AXE_CORE_VERSION=4.14.1
AXE_CORE_SHA256=e6b0ce02b84d892e2e33e403485e7f3d6c29e2be6df65daf44d89ba564139745
# shellcheck disable=SC2119 # no argument: the artefact of the commit under test
candidate
staging "${1:-}"; stack=$DIR
work=$(mktemp -d "${TMPDIR:-/tmp}/acc-pages.XXXXXX")
pub=acc-pages-public; look=""; caddy=""
cleanup() {
  docker rm -f -v "$pub" > /dev/null 2>&1 || true
  [ -z "$look" ] || kill "$look" 2> /dev/null || true
  down_all
  # The files of Caddy have another mode: its own image removes them.
  [ ! -d "$ACC_WORK/public/data/caddy" ] || docker run --rm -v "$ACC_WORK/public/data:/d" --entrypoint rm "$caddy" -rf /d/caddy > /dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP   # dash runs the EXIT trap only on exit

# 1. The examples, on the serve of the stack.
same_build "$stack" serve
commit=$(sha)
addr=$(cd "$stack" && docker compose port serve 7070 2> /dev/null | head -n 1)
case $addr in 0.0.0.0:*) addr=127.0.0.1:${addr##*:} ;; "[::]:"*) addr="[::1]:${addr##*:}" ;; "") acc_fail "serve of $stack publishes no port for 7070" ;; esac
BASE=http://$addr
ops=$(awk '$1 == "ops" { print $2 }' "$stack/secrets/serve_tokens" 2> /dev/null || true)
[ -n "$ops" ] || acc_fail "no ops token in $stack/secrets/serve_tokens"
printf 'authorization: Bearer %s\n' "$ops" > "$work/ops.header"   # a file, because a command line can be read by others
[ "$(curl -s --max-time 10 -H "@$work/ops.header" "$BASE/v1/status" | jq -r '.bigbrotr // empty')" = "$VERSION" ] \
  || acc_fail "GET $BASE/v1/status with the ops token does not name the version $VERSION"
git show "$commit:docs/spec/api.md" > "$work/api.md" || acc_fail "no docs/spec/api.md in $commit"
curl -fs --max-time 10 -H "@$work/ops.header" "$BASE/openapi.json" -o "$work/openapi.json" || acc_fail "no /openapi.json at $BASE"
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

# 2. The pages, as a visitor with no login gets them.
row=$(ch "$stack" "SELECT lower(hex(id)), lower(hex(pubkey)) FROM bigbrotr.events WHERE kind = 1 AND level = 'full' LIMIT 1")
ev=$(echo "$row" | cut -f1); author=$(echo "$row" | cut -f2)
echo "$ev $author" | grep -Eqx '[0-9a-f]{64} [0-9a-f]{64}' || acc_fail "no full event of kind 1 for the page of an event"
# The configuration of the running serve, with public access; every other key stays.
conf=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/etc/bigbrotr/bigbrotr.toml"}}{{.Source}}{{end}}{{end}}' "$(cid "$stack" serve)")
[ -f "$conf" ] || acc_fail "the serve of $stack has no mounted bigbrotr.toml"
awk '/^\[/ { t = $0 } t ~ /^\[serve\]/ && /^[ \t]*access[ \t]*=/ { next } { print }
     /^\[serve\]/ { print "access = \"public\""; done = 1 } END { if (!done) print "\n[serve]\naccess = \"public\"" }' "$conf" > "$work/public.toml"
chmod 644 "$work/public.toml" # serve reads it as another user; the work folder stays closed: it holds the ops token
docker rm -f -v "$pub" > /dev/null 2>&1 || true
(cd "$stack" && docker compose run -d --no-deps --name "$pub" -p 127.0.0.1::7070 -v "$work/public.toml:/etc/bigbrotr/bigbrotr.toml:ro" serve > "$work/public.log" 2>&1) \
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

# 3. Going public by the page.
caddy=$(sed -n 's/^ *image: *\(caddy[^ ]*\).*/\1/p' "$CANDIDATE/compose.yaml" | head -n 1)
[ -n "$caddy" ] || acc_fail "the compose.yaml of the build names no Caddy image"
install public --relays seeds:20 --since none; p=$DIR
sed -i '/^services:$/a\  proxy: {ports: !override ["127.0.0.1::80", "127.0.0.1::443"]}' "$p/compose.override.yaml"
mkdir -p "$p/local/caddy" && echo "tls internal" > "$p/local/caddy/tls.caddy"
sed -i -e '/^BIGBROTR_DOMAIN=/d' -e '/^COMPOSE_PROFILES=/d' "$p/.env"
printf 'BIGBROTR_DOMAIN=bigbrotr.test\nCOMPOSE_PROFILES=proxy\n' >> "$p/.env"
grep -q '^# access = "private"' "$p/bigbrotr.toml" || acc_fail "the bigbrotr.toml of init has no line '# access = \"private\"' in [serve]"
sed -i 's|^# access = "private".*|access = "public"\nurl = "wss://bigbrotr.test/relay"|' "$p/bigbrotr.toml"
bb "$p" config check > "$p/config-check.out" 2>&1 || { tail -n 20 "$p/config-check.out" >&2; acc_fail "config check after the steps of the page exited non-zero"; }
bb "$p" config env > /dev/null || acc_fail "config env after the steps of the page failed"
(cd "$p" && docker compose up -d > up.out 2>&1) || { tail -n 20 "$p/up.out" >&2; acc_fail "the public stack does not start"; }
port=$(cd "$p" && docker compose port proxy 443 | sed 's/.*://')
# A client that trusts nothing but the root of Caddy's own CA, at the place that the page names.
get() { curl -s --cacert "$p/data/caddy/caddy/pki/authorities/local/root.crt" -o /dev/null -w '%{http_code}' --max-time 10 --resolve "bigbrotr.test:$port:127.0.0.1" "https://bigbrotr.test:$port$1" || true; }
i=0
until [ "$(get /)" = 200 ]; do i=$((i + 1)); [ $i -le 60 ] || acc_fail "the first page gives $(get /) through the proxy after 180 s, want 200"; sleep 3; done
[ "$(get /v1/status)" = 401 ] || acc_fail "/v1/status gives $(get /v1/status) to a visitor through the proxy, want 401"
echo "$ACC_NAME: a new installation is public by the steps of the page"
