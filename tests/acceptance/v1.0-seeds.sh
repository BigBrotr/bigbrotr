#!/bin/sh
# v1.0 exit, row 10 of docs/EXIT.md#v1.0: the seed list validated over days (docs/spec/census.md#seeds). The files are
# those of the commit under test (COMMIT, the tag; lib.sh), read with git show, not from the working tree. Run it
# after the 7-day run of row 2 (v1.0-run7d.sh, run folder /data/staging/run7d), with the staging stack (project
# bigbrotr-staging), the source of the list, up. The files are read in the forms of census.md#seeds:
# config/seeds.txt starts with comment lines "# date: <YYYY-MM-DD>" and "# window: <start>/<end>" (UTC, an ISO 8601
# interval such as 2027-01-19T12:00Z/2027-01-19T18:30Z); config/cdn-ranges.txt has a first line "# date: <YYYY-MM-DD>",
# then one line per range "<CIDR> <provider> <source URL>". Pass values:
# - config/seeds.txt is written by the refresh of gates/seeds/ with a window of 48 hours: gates/seeds/ exists and the
#   window of the header spans 48 hours (172,800 s) at least;
# - each seed met the criteria of census.md#seeds over that window and over the 7 days of the run, by the script's own
#   SQL on the staging record:
#   - the census `open` + `read` check answered (open ok, and in the same round a read ok or a read fail with a
#     CLOSED reason other than rate-limited: the answers of census.md#health-evidence) in at least 90% of its attempts
#     (census open rows with status ok or fail; start value);
#   - its history sessions end ok, never violation or inconsistent: at least one ok `req` or `neg` session that ended
#     in the window, and none with status violation or inconsistent;
#   - it served at least one event in the last 7 days of the window (a sighting with src 0 first seen then);
#   - it is readable without AUTH and without payment: no census read row with reason auth-required or
#     payment-required, and no session with access auth, in the window;
#   - it is not an alias (registry state now), and it is the only URL of its host on the list;
# - config/seeds.txt and config/cdn-ranges.txt are dated at most 60 days before the tag (start value): the `# date:`
#   line of each file, against the date of the commit under test;
# - each range of config/cdn-ranges.txt names its source: every line that is not a comment has a CIDR, a provider and
#   a source URL (http:// or https://).
# Tools: docker compose, git, date, awk.
set -eu
ACC_NAME=v1.0-seeds
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" git date awk
P=bigbrotr-staging
# sch ARGS: clickhouse-client as admin of the staging ClickHouse (secrets/ch_admin of the install folder of $P, the label
# com.docker.compose.project.working_dir of its collect container).
sdir() { docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$(docker compose -p "$P" ps -q collect | head -n 1)"; }
sch() { CLICKHOUSE_PASSWORD=$(cat "$(sdir)/secrets/ch_admin") docker compose -p "$P" exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin "$@"; }
spg() { docker compose -p "$P" exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ' "$@"; }
RUN_LOG=/data/staging/run7d
fail() { acc_fail "$@"; }
c=$(sha) || exit 1
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
SEEDS=$tmp/seeds.txt
RANGES=$tmp/cdn-ranges.txt
{ git show "$c:config/seeds.txt" > "$SEEDS" 2> /dev/null && test -s "$SEEDS"; } || fail "no config/seeds.txt in $c: the seed list does not exist yet"
{ git show "$c:config/cdn-ranges.txt" > "$RANGES" 2> /dev/null && test -s "$RANGES"; } || fail "no config/cdn-ranges.txt in $c: the CDN range file does not exist yet"
[ "$(git cat-file -t "$c:gates/seeds" 2> /dev/null)" = tree ] || fail "no gates/seeds/ in $c: the refresh tool does not exist yet"
test -s "$RUN_LOG/RUN_START" || fail "no $RUN_LOG/RUN_START: the 7-day run of row 2 (v1.0-run7d.sh) has not run"
run_start=$(($(cat "$RUN_LOG/RUN_START") / 1000))
run_commit "$RUN_LOG"   # the 7-day run counts for the commit under test (docs/EXIT.md#runs)
echo "files of $c"

# Dates and the window.
tag_day=$(git log -1 --format=%cs "$c")
age() { echo $(( ($(date -u -d "$tag_day" +%s) - $(date -u -d "$1" +%s)) / 86400 )); }
hdr() { sed -n '/^#/!q; p' "$1" | sed -n "s/^# $2: *//p" | head -n 1; }  # hdr FILE KEY: the value of a header line
for f in "$SEEDS" "$RANGES"; do
  d=$(hdr "$f" date)
  echo "$d" | grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}' || fail "$f has no header line '# date: <YYYY-MM-DD>'"
  echo "$(basename "$f") dated $d, $(age "$d") days before the commit under test ($tag_day)"
  [ "$(age "$d")" -le 60 ] || fail "$f is dated more than 60 days before the tag"
done
head -n 1 "$RANGES" | grep -qE '^# date: [0-9]{4}-[0-9]{2}-[0-9]{2}$' || fail "the first line of $RANGES is not '# date: <YYYY-MM-DD>'"
w=$(hdr "$SEEDS" window)
echo "$w" | grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}Z/[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}Z' \
  || fail "$SEEDS has no header line '# window: <start>/<end>' in UTC (census.md#seeds): '$w'"
iso() { date -u -d "$(echo "$1" | sed 's/T/ /; s/Z$/ UTC/')" +%s; }
w_from=$(iso "${w%/*}"); w_to=$(iso "${w#*/}")
echo "window of the seed list: $w ($(( (w_to - w_from) / 3600 )) h)"
check $((w_to - w_from)) ">=" 172800 "the window of $SEEDS in seconds (48 hours)"

# Ranges name their source.
bad=$(grep -v '^[[:space:]]*#' "$RANGES" | grep -v '^[[:space:]]*$' \
  | awk '!(NF >= 3 && $1 ~ /^[0-9a-fA-F:.]+\/[0-9]+$/ && $3 ~ /^https?:\/\//)' | head -n 3)
[ -z "$bad" ] || fail "a line of $RANGES is not '<CIDR> <provider> <source URL>': $bad"
[ "$(grep -v '^[[:space:]]*#' "$RANGES" | grep -c .)" -gt 0 ] || fail "$RANGES holds no range"

# The seeds and their criteria, over each window.
urls=$(grep -o "^wss\?://[^[:space:]#]*" "$SEEDS" || true)
n=$(echo "$urls" | grep -c . || true)
[ "$n" -gt 0 ] || fail "$SEEDS holds no relay URL"
! echo "$urls" | grep -q "'" || fail "a seed URL holds a quote"
list=$(echo "$urls" | sed "s/.*/'&'/" | paste -sd, -)
echo "$n seeds"
hosts=$(sch --query "SELECT uniqExact(host), count() FROM (SELECT url, any(host) AS host FROM bigbrotr.relays WHERE url IN ($list) GROUP BY url) FORMAT TSV" < /dev/null)
[ "$(echo "$hosts" | cut -f2)" = "$n" ] || fail "$(echo "$hosts" | cut -f2) of $n seeds are relays of the staging registry"
[ "$(echo "$hosts" | cut -f1)" = "$n" ] || fail "two seeds share a host"
aliases=$(spg -c "SELECT count(*) FROM relay WHERE url IN ($list) AND state = 'alias'")
[ "$aliases" = 0 ] || fail "$aliases seeds are aliases"

criteria() {  # criteria FROM TO (Unix s): one line per seed that fails, "url attempts answered ok_sessions bad_sessions served auth"
  a="toDateTime64($1, 3)"; b="toDateTime64($2, 3)"
  first=$(sch --query "SELECT toUnixTimestamp(min(at)) FROM bigbrotr.checks" < /dev/null)
  [ "$first" -le "$1" ] || { echo "the staging record starts at $(date -u -d "@$first" +%F), after the window"; return 1; }
  sch --query "SELECT r.u, ifNull(o.attempts, 0), ifNull(o.answered, 0), ifNull(s.ok, 0), ifNull(s.bad, 0), ifNull(g.served, 0),
      ifNull(x.auth, 0) + ifNull(s.auth, 0)
    FROM (SELECT id, any(url) AS u FROM bigbrotr.relays WHERE url IN ($list) GROUP BY id) AS r
    LEFT JOIN (SELECT o.relay AS relay, count() AS attempts, countIf(o.status = 'ok' AND rd.ok = 1) AS answered
               FROM (SELECT relay, round, status FROM bigbrotr.checks
                     WHERE type = 'open' AND method < 128 AND status IN ('ok', 'fail') AND at >= $a AND at < $b) AS o
               LEFT JOIN (SELECT relay, round, max(status = 'ok' OR (status = 'fail' AND reason NOT IN ('timeout', 'protocol', 'dns',
                                 'port-closed', 'unreachable', 'tls', 'http', 'blocked-address', 'rate-limited'))) AS ok FROM bigbrotr.checks
                          WHERE type = 'read' AND method < 128 AND at >= $a AND at < $b GROUP BY relay, round) AS rd
               ON rd.relay = o.relay AND rd.round = o.round
               GROUP BY o.relay) AS o ON o.relay = r.id
    LEFT JOIN (SELECT relay, countIf(status = 'ok') AS ok, countIf(status IN ('violation', 'inconsistent')) AS bad,
                      countIf(access = 'auth') AS auth
               FROM bigbrotr.sessions FINAL WHERE method IN ('req', 'neg') AND status != 'open' AND ended >= $a AND ended < $b
               GROUP BY relay) AS s ON s.relay = r.id
    LEFT JOIN (SELECT relay, count() AS served FROM bigbrotr.sightings
               WHERE src = 0 AND first_seen >= greatest($a, $b - INTERVAL 7 DAY) AND first_seen < $b GROUP BY relay) AS g ON g.relay = r.id
    LEFT JOIN (SELECT relay, count() AS auth FROM bigbrotr.checks
               WHERE type = 'read' AND method < 128 AND reason IN ('auth-required', 'payment-required') AND at >= $a AND at < $b
               GROUP BY relay) AS x ON x.relay = r.id
    FORMAT TSV" < /dev/null | awk '$2 == 0 || $3 < 0.9 * $2 || $4 == 0 || $5 > 0 || $6 == 0 || $7 > 0'
}
for w in "$w_from $w_to the window of the list" "$run_start $((run_start + 7 * 86400)) the 7 days of the run"; do
  from=${w%% *}; rest=${w#* }; to=${rest%% *}; what=${rest#* }
  out=$(criteria "$from" "$to") || fail "over $what: $out"
  if [ -n "$out" ]; then
    echo "seeds that miss a criterion over $what (url, attempts, answered, ok sessions, violation or inconsistent, served, auth):"
    echo "$out" | head -n 20
    fail "$(echo "$out" | grep -c .) seeds miss a criterion over $what"
  fi
  echo "every seed met the criteria over $what"
done
