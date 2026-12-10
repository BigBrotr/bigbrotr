#!/bin/sh
# v0.6 exit, row 7 of docs/EXIT.md#v0.6: going public behind the proxy (docs/spec/deploy.md#public,
# docs/spec/security.md#public-mode), with the internal CA of Caddy.
# The build under test is a candidate build (docs/spec/cli.md#upgrade): BUILD names the folder of its compose.yaml and
# SHA256SUMS; without it the script downloads the artefacts of the green push run of ci.yml for the commit of HEAD
# (docs/spec/code.md#ci). In a new install folder under SCRATCH (`init --yes --relays seeds:20 --since none`, its own
# Compose project) the script runs the steps of the section with the name bigbrotr.test:
# 1. `.env`: BIGBROTR_DOMAIN=bigbrotr.test and COMPOSE_PROFILES=proxy;
# 2. `bigbrotr.toml`: `[serve] access = "public"`, then `./bigbrotr config check` exits 0;
# 3. `./bigbrotr config env`, then `docker compose up -d`;
# 4. from an anonymous client (curl, no token) that trusts only the root certificate of the internal CA of Caddy:
#    `curl -sI https://bigbrotr.test/` gives 200 and `curl -s https://bigbrotr.test/v1/status` gives 401.
# The site uses the internal CA through a file of the operator's Caddy additions, local/caddy/tls-internal, that holds
# `tls internal`. So that the install meets nothing of this host, compose.override.yaml (the operator's file,
# docs/spec/deploy.md#compose-override) removes the host ports of clickhouse and serve, publishes the proxy on
# 127.0.0.1:$HTTP_PORT and 127.0.0.1:$HTTPS_PORT only, and moves the edge subnet to $EDGE_SUBNET (the remedy of
# docs/spec/deploy.md#compose-yaml when the subnet collides, for example with staging); curl reaches the name with
# --resolve.
# Pass: `/` 200 and `/v1/status` 401 as above; the test xff_ignored_from_edge_gateway passes (cargo test).
# The install and its containers are removed at the end (KEEP=1 keeps them). Tools: docker compose 2.24 or newer, gh,
# sha256sum, curl, cargo.
set -eu
DOMAIN=bigbrotr.test
HTTP_PORT=${HTTP_PORT:-18080}
HTTPS_PORT=${HTTPS_PORT:-18443}
EDGE_SUBNET=${EDGE_SUBNET:-172.31.254.0/28}
name=v0.6-public
fail() { echo "$name: $*" >&2; exit 1; }

src=$(grep -rls "fn xff_ignored_from_edge_gateway" crates/ 2> /dev/null | head -n 1 || true)
[ -n "$src" ] || fail "the test xff_ignored_from_edge_gateway does not exist yet (lane serve): not built, so not passed"
crate=$(sed -n 's/^name = "\(.*\)"/\1/p' "$(echo "$src" | cut -d/ -f1-2)/Cargo.toml" | head -n 1)
out=$(cargo test --locked -q -p "$crate" xff_ignored_from_edge_gateway 2>&1) || { echo "$out" | tail -n 20 >&2; fail "xff_ignored_from_edge_gateway fails"; }
echo "$out" | grep -q 'test result: ok. [1-9]' || fail "xff_ignored_from_edge_gateway did not run"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
scratch=${SCRATCH:-/work/scratch}
work=$(mktemp -d "$scratch/acc-v06-public.XXXXXX")
proj=$(basename "$work" | tr 'A-Z.' 'a-z-')
i=$work/install
dc() (cd "$i" && COMPOSE_PROJECT_NAME=$proj exec docker compose "$@")
bb() (cd "$i" && COMPOSE_PROJECT_NAME=$proj exec ./bigbrotr "$@")
cleanup() {
  [ "${KEEP:-}" = 1 ] && { echo "$name: kept $work (Compose project $proj)" >&2; return; }
  if [ -f "$i/compose.yaml" ]; then
    dc down --volumes --remove-orphans > /dev/null 2>&1 || true
    # Caddy runs as root, so its certificates in the data folder belong to root.
    caddy=$(sed -n 's/^ *image: *\(caddy[^ ]*\).*/\1/p' "$i/compose.yaml" | head -n 1)
    if [ -d "$i/data/caddy" ] && [ -n "$caddy" ]; then docker run --rm -v "$i/data:/d" --entrypoint rm "$caddy" -rf /d/caddy > /dev/null 2>&1 || true; fi
  fi
  rm -rf "$work" 2> /dev/null || echo "$name: remove $work by hand" >&2
}
trap cleanup EXIT

# The candidate build of this commit.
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
{ [ -f "$build/compose.yaml" ] && [ -f "$build/SHA256SUMS" ]; } || fail "$build does not hold compose.yaml and SHA256SUMS"
(cd "$build" && grep ' compose.yaml$' SHA256SUMS | sha256sum -c --status -) || fail "compose.yaml of $build does not match its SHA256SUMS"
head -n 1 "$build/compose.yaml" | grep -q "BigBrotr $version " || fail "compose.yaml of $build is not of BigBrotr $version"
image=$(sed -n 's/^ *image: *\(ghcr\.io\/bigbrotr\/bigbrotr[^ ]*\).*/\1/p' "$build/compose.yaml" | head -n 1)
[ -n "$image" ] || fail "compose.yaml of $build names no bigbrotr image"
grep -q '^  proxy:' "$build/compose.yaml" || fail "compose.yaml of $build has no proxy service"

mkdir "$i" && cp "$build/compose.yaml" "$i/"
(cd "$i" && docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/work" -w /work "$image" init --yes --relays seeds:20 --since none \
  > init.log 2>&1) || { tail -n 20 "$i/init.log" >&2; fail "init --yes failed"; }
cat > "$i/compose.override.yaml" <<EOF
services:
  clickhouse: {ports: !reset []}
  serve: {ports: !reset [], environment: {BIGBROTR_EDGE_SUBNET: "$EDGE_SUBNET"}}
  proxy: {ports: !override ["127.0.0.1:$HTTP_PORT:80", "127.0.0.1:$HTTPS_PORT:443"]}
networks:
  edge: {ipam: {config: !override [{subnet: "$EDGE_SUBNET"}]}}
EOF
mkdir -p "$i/local/caddy" && echo "tls internal" > "$i/local/caddy/tls-internal"

# 1. .env: the domain and the proxy profile, in the operator's lines.
grep -v -e '^BIGBROTR_DOMAIN=' -e '^COMPOSE_PROFILES=' "$i/.env" > "$i/.env.new" || true
printf 'BIGBROTR_DOMAIN=%s\nCOMPOSE_PROFILES=proxy\n' "$DOMAIN" >> "$i/.env.new" && mv "$i/.env.new" "$i/.env"
# 2. bigbrotr.toml: public access.
grep -q '^# access = "private"' "$i/bigbrotr.toml" || fail "bigbrotr.toml written by init has no line '# access = \"private\"' under [serve]"
sed 's/^# access = "private".*/access = "public"/' "$i/bigbrotr.toml" > "$i/bigbrotr.toml.new" && mv "$i/bigbrotr.toml.new" "$i/bigbrotr.toml"
bb config check > "$i/config-check.log" 2>&1 || { tail -n 20 "$i/config-check.log" >&2; fail "config check does not exit 0 after the two steps"; }
# 3. config env, docker compose up -d.
bb config env > "$i/config-env.log" 2>&1 || { tail -n 20 "$i/config-env.log" >&2; fail "config env failed"; }
dc up -d > "$i/up.log" 2>&1 || { tail -n 20 "$i/up.log" >&2; fail "docker compose up -d failed"; }
# 4. An anonymous client that trusts only the internal CA of Caddy.
ca=$work/root.crt; n=0
until dc exec -T proxy cat /data/caddy/pki/authorities/local/root.crt > "$ca" 2> /dev/null && [ -s "$ca" ]; do
  n=$((n + 1)); [ $n -lt 60 ] || fail "Caddy made no root certificate of its internal CA in 180 s"; sleep 3
done
get() { curl -s -o /dev/null -w '%{http_code}' --max-time 10 --cacert "$ca" --resolve "$DOMAIN:$HTTPS_PORT:127.0.0.1" "$@" || true; }
n=0
until [ "$(get -I "https://$DOMAIN:$HTTPS_PORT/")" = 200 ]; do
  n=$((n + 1)); [ $n -lt 60 ] || fail "https://$DOMAIN/ does not give 200 to an anonymous client (last: $(get -I "https://$DOMAIN:$HTTPS_PORT/"))"; sleep 3
done
code=$(get "https://$DOMAIN:$HTTPS_PORT/v1/status")
[ "$code" = 401 ] || fail "https://$DOMAIN/v1/status gives $code to an anonymous client, not 401"
echo "$name: through Caddy with its internal CA, / gives 200 and /v1/status gives 401 to an anonymous client; xff_ignored_from_edge_gateway passes"
