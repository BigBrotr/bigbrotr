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
# compose.override.yaml (the operator's file, docs/spec/deploy.md#compose-override) is the one of lib.sh `install` (no
# host port for clickhouse and serve, its own free edge subnet) plus one line that publishes the proxy on 127.0.0.1 only,
# on ports that Docker picks; curl reaches the name with --resolve on the port of 443.
# Pass: `/` 200 and `/v1/status` 401 as above; the test xff_ignored_from_edge_gateway (exact name, in any module) of the
# commit under test passes, run as `tools/gate full` runs `cargo test` (docs/spec/security.md, tools/gate of that
# commit): in a scratch worktree of the commit, `cargo test --workspace --locked` (here with the test name as filter),
# RUST_TEST_THREADS=8, no RUSTC_WRAPPER, the gate's `ulimit -v` when its tools/gate has one, and BB_TEST_CLICKHOUSE and
# BB_TEST_POSTGRES as tools/gate exports them, pointed at the two engines of the commit's own development
# compose.yaml. Those engines run in a scratch Compose project (its own name, empty volumes, ports that Docker picks on
# 127.0.0.1, so the shared development engines are not touched) and must be ClickHouse 26.8.* and PostgreSQL 18.*, as
# the gate checks. The script removes the worktree and that project (with its volumes) after the test.
# Tools: docker, docker compose, gh, git, sha256sum, curl, cargo.
set -eu
ACC_NAME=v0.6-public
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git sha256sum curl cargo
DOMAIN=bigbrotr.test
T=xff_ignored_from_edge_gateway

# The names this script sets are never ones that the lib.sh functions set (lib.sh has no `local`).
commit=$(sha)
src=$(git grep -l -w -F "fn $T" "$commit" -- crates/ 2> /dev/null | head -n 1 | cut -d: -f2- || true)
[ -n "$src" ] || acc_fail "the test $T does not exist yet in $commit (lane serve): not built, so not passed"
src_dir=/work/scratch/acc-v06-public-src.$$
eng=acc-v06-public-engines-$$
eng_yaml=$src_dir.engines.yaml
engc() { (cd "$src_dir" && docker compose -p "$eng" -f compose.yaml -f "$eng_yaml" "$@"); }
rmsrc() {
  [ ! -f "$eng_yaml" ] || engc down -v --remove-orphans > /dev/null 2>&1 || true
  rm -f "$eng_yaml"
  git worktree remove --force "$src_dir" > /dev/null 2>&1 || rm -rf "$src_dir"
  git worktree prune
}
trap rmsrc EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
git worktree add -q --detach "$src_dir" "$commit" > /dev/null 2>&1 || acc_fail "cannot check out $commit in $src_dir"
# The environment of the tests in tools/gate of the commit: its two URLs and its memory limit.
# shellcheck disable=SC2016 # the $ is a literal of tools/gate
gate_ch=$(sed -n 's/^export BB_TEST_CLICKHOUSE=\${BB_TEST_CLICKHOUSE:-\(.*\)}$/\1/p' "$src_dir/tools/gate")
# shellcheck disable=SC2016 # the $ is a literal of tools/gate
gate_pg=$(sed -n 's/^export BB_TEST_POSTGRES=\${BB_TEST_POSTGRES:-\(.*\)}$/\1/p' "$src_dir/tools/gate")
{ [ -n "$gate_ch" ] && [ -n "$gate_pg" ]; } || acc_fail "tools/gate of $commit exports no BB_TEST_CLICKHOUSE and BB_TEST_POSTGRES"
gate_vmem=$(sed -n "s/^LIMIT='ulimit -v \([0-9][0-9]*\)'\$/\1/p" "$src_dir/tools/gate")
# The engines of the commit's development compose.yaml, in a scratch project.
printf 'services:\n  clickhouse: {ports: !override ["127.0.0.1::8123"]}\n  postgres: {ports: !override ["127.0.0.1::5432"]}\n' > "$eng_yaml"
engc up -d --wait clickhouse postgres > "$src_dir.engines.log" 2>&1 \
  || { tail -n 20 "$src_dir.engines.log" >&2; rm -f "$src_dir.engines.log"; acc_fail "the engines of the compose.yaml of $commit do not start"; }
rm -f "$src_dir.engines.log"
ch_port=$(engc port clickhouse 8123 | sed -n 's/^127\.0\.0\.1:\([0-9][0-9]*\)$/\1/p' | head -n 1)
pg_port=$(engc port postgres 5432 | sed -n 's/^127\.0\.0\.1:\([0-9][0-9]*\)$/\1/p' | head -n 1)
{ [ -n "$ch_port" ] && [ -n "$pg_port" ]; } || acc_fail "the scratch engines publish no port on 127.0.0.1"
test_ch=$(echo "$gate_ch" | sed "s|@[^/@]*\$|@127.0.0.1:$ch_port|; s|@[^/@]*/|@127.0.0.1:$ch_port/|")
test_pg=$(echo "$gate_pg" | sed "s|@[^/@]*/|@127.0.0.1:$pg_port/|")
case $test_ch in *"@127.0.0.1:$ch_port"*) ;; *) acc_fail "cannot point the BB_TEST_CLICKHOUSE of tools/gate ($gate_ch) at the scratch engine" ;; esac
case $test_pg in *"@127.0.0.1:$pg_port/"*) ;; *) acc_fail "cannot point the BB_TEST_POSTGRES of tools/gate ($gate_pg) at the scratch engine" ;; esac
ch_ver=$(curl -sf "$test_ch/?query=SELECT%20version()" || true)
pg_ver=$(engc exec -T postgres psql -U bigbrotr -d postgres -Atc 'SHOW server_version' < /dev/null 2> /dev/null || true)
case $ch_ver in 26.8.*) ;; *) acc_fail "the scratch ClickHouse is '${ch_ver:-not reachable}', want 26.8 as tools/gate" ;; esac
case $pg_ver in 18.*) ;; *) acc_fail "the scratch PostgreSQL is '${pg_ver:-not reachable}', want 18 as tools/gate" ;; esac
test_code=0
# shellcheck disable=SC3045 # ulimit -v of dash, as tools/gate runs it
test_out=$(cd "$src_dir" && unset RUSTC_WRAPPER && { [ -z "$gate_vmem" ] || ulimit -v "$gate_vmem"; } \
  && BB_TEST_CLICKHOUSE=$test_ch BB_TEST_POSTGRES=$test_pg RUST_TEST_THREADS=8 CARGO_TARGET_DIR="$ACC_WORK/cargo-target" \
     cargo test --workspace --locked "$T" 2>&1) || test_code=$?
rmsrc; trap - EXIT
[ "$test_code" = 0 ] || { echo "$test_out" | tail -n 20 >&2; acc_fail "$T fails at $commit (engines and environment of tools/gate)"; }
echo "$test_out" | grep -qE "^test ([A-Za-z0-9_]+::)*$T \.\.\. ok\$" || acc_fail "the test $T did not run at $commit (no line 'test ...$T ... ok')"

# shellcheck disable=SC2119 # no argument: the CI artefact `candidate`
candidate
grep -q '^  proxy:' "$CANDIDATE/compose.yaml" || acc_fail "the compose.yaml of the build has no proxy service"
caddy=$(sed -n 's/^ *image: *\(caddy[^ ]*\).*/\1/p' "$CANDIDATE/compose.yaml" | head -n 1)
[ -n "$caddy" ] || acc_fail "the compose.yaml of the build names no Caddy image"
pub_dir="$ACC_WORK/v06-public"
# rmcaddy: the files of Caddy belong to root; remove them through its image, so the folder can go.
rmcaddy() { if [ -d "$pub_dir/data/caddy" ]; then docker run --rm -v "$pub_dir/data:/d" --entrypoint rm "$caddy" -rf /d/caddy > /dev/null 2>&1 || true; fi; }
[ -d "$pub_dir" ] && { (cd "$pub_dir" && docker compose down -v --remove-orphans > /dev/null 2>&1) || true; rmcaddy; }
trap 'down_all; rmcaddy' EXIT
install v06-public --relays seeds:20 --since none; inst=$DIR
grep -q '^services:$' "$inst/compose.override.yaml" || acc_fail "the compose.override.yaml of install has no services: line"
sed -i '/^services:$/a\  proxy: {ports: !override ["127.0.0.1::80", "127.0.0.1::443"]}' "$inst/compose.override.yaml"
mkdir -p "$inst/local/caddy" && echo "tls internal" > "$inst/local/caddy/tls.caddy"

# 1. .env: the domain and the proxy profile, in the operator's lines.
grep -v -e '^BIGBROTR_DOMAIN=' -e '^COMPOSE_PROFILES=' "$inst/.env" > "$inst/.env.new" || true
printf 'BIGBROTR_DOMAIN=%s\nCOMPOSE_PROFILES=proxy\n' "$DOMAIN" >> "$inst/.env.new" && mv "$inst/.env.new" "$inst/.env"
# 2. bigbrotr.toml: public access.
grep -q '^# access = "private"' "$inst/bigbrotr.toml" || acc_fail "bigbrotr.toml written by init has no line '# access = \"private\"' under [serve]"
sed -i 's/^# access = "private".*/access = "public"/' "$inst/bigbrotr.toml"
bb "$inst" config check > "$inst/config-check.log" 2>&1 || { tail -n 20 "$inst/config-check.log" >&2; acc_fail "config check does not exit 0 after the two steps"; }
# 3. config env, docker compose up -d.
bb "$inst" config env > "$inst/config-env.log" 2>&1 || { tail -n 20 "$inst/config-env.log" >&2; acc_fail "config env failed"; }
(cd "$inst" && docker compose up -d > up.log 2>&1) || { tail -n 20 "$inst/up.log" >&2; acc_fail "docker compose up -d failed"; }
port=$(cd "$inst" && docker compose port proxy 443 | sed -n 's/^127\.0\.0\.1:\([0-9][0-9]*\)$/\1/p' | head -n 1)
[ -n "$port" ] || acc_fail "the proxy publishes no port for 443 on 127.0.0.1"
# 4. An anonymous client that trusts only the root of the internal CA of Caddy, at its place in the data folder.
data=$(sed -n 's/^BIGBROTR_DATA=//p' "$inst/.env" | tail -n 1)
data=$(cd "$inst" && cd "$data" && pwd) || acc_fail "the data folder of the install is not found"
ca=$inst/root.crt; tries=0
until docker run --rm -v "$data/caddy:/c:ro" --entrypoint cat "$caddy" /c/caddy/pki/authorities/local/root.crt > "$ca" 2> /dev/null && [ -s "$ca" ]; do
  tries=$((tries + 1)); [ $tries -lt 60 ] || acc_fail "no root certificate at \${BIGBROTR_DATA}/caddy/caddy/pki/authorities/local/root.crt after 180 s"; sleep 3
done
get() { curl -s -o /dev/null -w '%{http_code}' --max-time 10 --cacert "$ca" --resolve "$DOMAIN:$port:127.0.0.1" "$@" || true; }
tries=0
until [ "$(get -I "https://$DOMAIN:$port/")" = 200 ]; do
  tries=$((tries + 1)); [ $tries -lt 60 ] || acc_fail "https://$DOMAIN/ does not give 200 to an anonymous client (last: $(get -I "https://$DOMAIN:$port/"))"; sleep 3
done
code=$(get "https://$DOMAIN:$port/v1/status")
[ "$code" = 401 ] || acc_fail "https://$DOMAIN/v1/status gives $code to an anonymous client, want 401"
echo "$ACC_NAME: through Caddy with its internal CA, / gives 200 and /v1/status gives 401 to an anonymous client; xff_ignored_from_edge_gateway passes"
