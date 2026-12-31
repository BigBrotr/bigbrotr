#!/bin/sh
# Is each relay of the shipped list worth starting from? The list of the commit under test (docs/spec/census.md#seeds)
# against the record of the installation that made it.
#   sh tests/acceptance/seeds.sh [FOLDER]   after run.sh start 7d
# The window of the list is at least 48 h. Each seed is a relay of the registry, no alias, and the only one of its host.
# Over the window, and over the 7 days of the run, each seed
# - answered `open` and `read` of the census in at least 90% of its attempts, as docs/spec/census.md#health-evidence counts;
# - ended at least one `ok` session of history, and none as violation or inconsistent;
# - served an event in the last 7 days;
# - asked for no AUTH and no payment.
# The form of the two files and their age are held by the tests seeds_file_parses, cdn_ranges_parse and release_check.
# Tools: docker compose, git, date, awk.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" git date awk
staging "${1:-}"; ran 7d
seeds=$(git show "$(sha):config/seeds.txt") || acc_fail "no config/seeds.txt in the commit under test"
w=$(printf '%s\n' "$seeds" | sed -n 's/^# window: //p')
{ from=$(date -u -d "${w%/*}" +%s) && to=$(date -u -d "${w#*/}" +%s); } 2> /dev/null || acc_fail "config/seeds.txt names no window <start>/<end>: '$w'"
check $((to - from)) ">=" 172800 "the window of config/seeds.txt in seconds"

urls=$(printf '%s\n' "$seeds" | grep -oE '^wss?://[^[:space:]#]+') || acc_fail "config/seeds.txt names no relay"
n=$(echo "$urls" | grep -c .)
list=$(echo "$urls" | sed "s/'/\\\\'/g; s/.*/'&'/" | paste -sd, -)
known=$(ch "$DIR" "SELECT toString(count()) || ' ' || toString(uniqExact(host)) FROM (SELECT url, any(host) AS host FROM bigbrotr.relays WHERE url IN ($list) GROUP BY url)")
[ "$known" = "$n $n" ] || acc_fail "$n seeds; the registry knows ${known% *} of them, on ${known#* } hosts"
alias=$(pg "$DIR" "SELECT count(*) FROM relay WHERE url IN ($(echo "$urls" | sed "s/'/''/g; s/.*/'&'/" | paste -sd, -)) AND state = 'alias'")
check "$alias" == 0 "seeds that are an alias"

criteria() {  # criteria FROM TO (seconds): "url attempts answered ok bad served auth" of each seed that misses one
  a="toDateTime64($1, 3)"; b="toDateTime64($2, 3)"
  [ "$(ch "$DIR" "SELECT toUnixTimestamp(min(at)) FROM bigbrotr.checks")" -le "$1" ] || acc_fail "the record starts after $(date -u -d "@$1" +%FT%RZ)"
  ch "$DIR" "SELECT r.u, ifNull(o.attempts, 0), ifNull(o.answered, 0), ifNull(s.ok, 0), ifNull(s.bad, 0), ifNull(g.served, 0), ifNull(x.auth, 0) + ifNull(s.auth, 0)
    FROM (SELECT id, any(url) AS u FROM bigbrotr.relays WHERE url IN ($list) GROUP BY id) AS r
    LEFT JOIN (SELECT o.relay AS relay, count() AS attempts, countIf(o.status = 'ok' AND rd.ok = 1) AS answered
               FROM (SELECT relay, round, status FROM bigbrotr.checks
                     WHERE type = 'open' AND method < 128 AND status IN ('ok', 'fail') AND at >= $a AND at < $b) AS o
               LEFT JOIN (SELECT relay, round, max(status = 'ok' OR (status = 'fail' AND reason NOT IN ('timeout', 'protocol', 'dns',
                                 'port-closed', 'unreachable', 'tls', 'http', 'blocked-address', 'rate-limited'))) AS ok FROM bigbrotr.checks
                          WHERE type = 'read' AND method < 128 AND at >= $a AND at < $b GROUP BY relay, round) AS rd
               ON rd.relay = o.relay AND rd.round = o.round
               GROUP BY o.relay) AS o ON o.relay = r.id
    LEFT JOIN (SELECT relay, countIf(status = 'ok') AS ok, countIf(status IN ('violation', 'inconsistent')) AS bad, countIf(access = 'auth') AS auth
               FROM bigbrotr.sessions FINAL WHERE method IN ('req', 'neg') AND status != 'open' AND ended >= $a AND ended < $b
               GROUP BY relay) AS s ON s.relay = r.id
    LEFT JOIN (SELECT relay, count() AS served FROM bigbrotr.sightings
               WHERE src = 0 AND first_seen >= greatest($a, $b - INTERVAL 7 DAY) AND first_seen < $b GROUP BY relay) AS g ON g.relay = r.id
    LEFT JOIN (SELECT relay, count() AS auth FROM bigbrotr.checks
               WHERE type = 'read' AND method < 128 AND reason IN ('auth-required', 'payment-required') AND at >= $a AND at < $b
               GROUP BY relay) AS x ON x.relay = r.id
    FORMAT TSV" > "$RUN/seeds.tsv" || acc_fail "the criteria cannot be read"
  check "$(grep -c . "$RUN/seeds.tsv")" == "$n" "seeds in the answer"
  awk '$2 == 0 || $3 < 0.9 * $2 || $4 == 0 || $5 > 0 || $6 == 0 || $7 > 0' "$RUN/seeds.tsv"
}
for w in "$from $to" "$((START / 1000)) $((START / 1000 + 604800))"; do
  bad=$(criteria "${w% *}" "${w#* }") || exit 1
  [ -z "$bad" ] || { echo "url, attempts, answered, ok sessions, violation or inconsistent, served, auth:"; echo "$bad"
    acc_fail "$(echo "$bad" | grep -c .) of $n seeds miss a criterion from $(date -u -d "@${w% *}" +%FT%RZ) to $(date -u -d "@${w#* }" +%FT%RZ)"; } >&2
done
echo "$ACC_NAME: $n seeds met each criterion over the window of the list and over the 7 days of the run"
