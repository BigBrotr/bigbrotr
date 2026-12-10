#!/bin/sh
# v0.6 exit, row 7 of docs/EXIT.md#v0.6: going public behind the proxy (docs/spec/deploy.md#public,
# docs/spec/security.md#public-mode), with the internal CA of Caddy.
# The build is the CI artefact `candidate` of the commit under test (docs/spec/code.md#artefacts). In a new install folder
# (`init --yes --relays seeds:20 --since none`, its own Compose project) the script runs the steps of the section with
# the name bigbrotr.test:
# 1. `.env`: BIGBROTR_DOMAIN=bigbrotr.test and COMPOSE_PROFILES=proxy;
# 2. `bigbrotr.toml`: `[serve] access = "public"`, then `./bigbrotr config check` exits 0;
# 3. `./bigbrotr config env`, then `docker compose up -d`;
# 4. from an anonymous client (curl, no token): `curl -sI https://bigbrotr.test/` gives 200 and
#    `curl -s https://bigbrotr.test/v1/status` gives 401.
# The internal CA (docs/spec/deploy.md#public): `local/caddy/tls.caddy` holds `tls internal`, which the generated
# Caddyfile imports; the client trusts only the root at ${BIGBROTR_DATA}/caddy/caddy/pki/authorities/local/root.crt
# (Caddy runs as root and keeps that folder mode 700, so the script reads it through the Caddy image).
# compose.override.yaml (the operator's file, docs/spec/deploy.md#compose-override) removes the host ports of clickhouse
# and serve, publishes the proxy on 127.0.0.1 only and moves the edge subnet, so the install meets nothing of this host;
# curl reaches the name with --resolve.
# Pass: `/` 200 and `/v1/status` 401 as above; the test xff_ignored_from_edge_gateway passes (cargo test).
# Tools: docker, docker compose, gh, git, sha256sum, curl, cargo.
set -eu
ACC_NAME=v0.6-public
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git sha256sum curl cargo
DOMAIN=bigbrotr.test
HTTP_PORT=18080
HTTPS_PORT=18443
EDGE_SUBNET=172.31.254.0/28

src=$(grep -rls "fn xff_ignored_from_edge_gateway" crates/ 2> /dev/null | head -n 1 || true)
[ -n "$src" ] || acc_fail "the test xff_ignored_from_edge_gateway does not exist yet (lane serve): not built, so not passed"
crate=$(sed -n 's/^name = "\(.*\)"/\1/p' "$(echo "$src" | cut -d/ -f1-2)/Cargo.toml" | head -n 1)
out=$(cargo test --locked -q -p "$crate" xff_ignored_from_edge_gateway 2>&1) || { echo "$out" | tail -n 20 >&2; acc_fail "xff_ignored_from_edge_gateway fails"; }
echo "$out" | grep -q 'test result: ok. [1-9]' || acc_fail "xff_ignored_from_edge_gateway did not run"

# shellcheck disable=SC2119 # no argument: the CI artefact `candidate`
candidate
grep -q '^  proxy:' "$CANDIDATE/compose.yaml" || acc_fail "the compose.yaml of the build has no proxy service"
caddy=$(sed -n 's/^ *image: *\(caddy[^ ]*\).*/\1/p' "$CANDIDATE/compose.yaml" | head -n 1)
[ -n "$caddy" ] || acc_fail "the compose.yaml of the build names no Caddy image"
dir="$ACC_WORK/v06-public"
# rmcaddy: the files of Caddy belong to root; remove them through its image, so the folder can go.
rmcaddy() { if [ -d "$dir/data/caddy" ]; then docker run --rm -v "$dir/data:/d" --entrypoint rm "$caddy" -rf /d/caddy > /dev/null 2>&1 || true; fi; }
[ -d "$dir" ] && { (cd "$dir" && docker compose down -v --remove-orphans > /dev/null 2>&1) || true; rmcaddy; }
trap 'down_all; rmcaddy' EXIT
install v06-public --relays seeds:20 --since none; i=$DIR
cat > "$i/compose.override.yaml" <<OVR
services:
  clickhouse: {ports: !reset []}
  serve: {ports: !reset [], environment: {BIGBROTR_EDGE_SUBNET: "$EDGE_SUBNET"}}
  proxy: {ports: !override ["127.0.0.1:$HTTP_PORT:80", "127.0.0.1:$HTTPS_PORT:443"]}
networks:
  edge: {ipam: {config: !override [{subnet: "$EDGE_SUBNET"}]}}
OVR
mkdir -p "$i/local/caddy" && echo "tls internal" > "$i/local/caddy/tls.caddy"

# 1. .env: the domain and the proxy profile, in the operator's lines.
grep -v -e '^BIGBROTR_DOMAIN=' -e '^COMPOSE_PROFILES=' "$i/.env" > "$i/.env.new" || true
printf 'BIGBROTR_DOMAIN=%s\nCOMPOSE_PROFILES=proxy\n' "$DOMAIN" >> "$i/.env.new" && mv "$i/.env.new" "$i/.env"
# 2. bigbrotr.toml: public access.
grep -q '^# access = "private"' "$i/bigbrotr.toml" || acc_fail "bigbrotr.toml written by init has no line '# access = \"private\"' under [serve]"
sed -i 's/^# access = "private".*/access = "public"/' "$i/bigbrotr.toml"
bb "$i" config check > "$i/config-check.log" 2>&1 || { tail -n 20 "$i/config-check.log" >&2; acc_fail "config check does not exit 0 after the two steps"; }
# 3. config env, docker compose up -d.
bb "$i" config env > "$i/config-env.log" 2>&1 || { tail -n 20 "$i/config-env.log" >&2; acc_fail "config env failed"; }
(cd "$i" && docker compose up -d > up.log 2>&1) || { tail -n 20 "$i/up.log" >&2; acc_fail "docker compose up -d failed"; }
# 4. An anonymous client that trusts only the root of the internal CA of Caddy, at its place in the data folder.
data=$(sed -n 's/^BIGBROTR_DATA=//p' "$i/.env" | tail -n 1)
data=$(cd "$i" && cd "$data" && pwd) || acc_fail "the data folder of the install is not found"
ca=$i/root.crt; n=0
until docker run --rm -v "$data/caddy:/c:ro" --entrypoint cat "$caddy" /c/caddy/pki/authorities/local/root.crt > "$ca" 2> /dev/null && [ -s "$ca" ]; do
  n=$((n + 1)); [ $n -lt 60 ] || acc_fail "no root certificate at \${BIGBROTR_DATA}/caddy/caddy/pki/authorities/local/root.crt after 180 s"; sleep 3
done
get() { curl -s -o /dev/null -w '%{http_code}' --max-time 10 --cacert "$ca" --resolve "$DOMAIN:$HTTPS_PORT:127.0.0.1" "$@" || true; }
n=0
until [ "$(get -I "https://$DOMAIN:$HTTPS_PORT/")" = 200 ]; do
  n=$((n + 1)); [ $n -lt 60 ] || acc_fail "https://$DOMAIN/ does not give 200 to an anonymous client (last: $(get -I "https://$DOMAIN:$HTTPS_PORT/"))"; sleep 3
done
code=$(get "https://$DOMAIN:$HTTPS_PORT/v1/status")
[ "$code" = 401 ] || acc_fail "https://$DOMAIN/v1/status gives $code to an anonymous client, want 401"
echo "$ACC_NAME: through Caddy with its internal CA, / gives 200 and /v1/status gives 401 to an anonymous client; xff_ignored_from_edge_gateway passes"
