#!/bin/sh
# v0.3 exit, row 15 of docs/EXIT.md#v0.3: alerts leave the host (docs/spec/deploy.md#monitoring). One installation of
# the build with a file:// backup target (so BackupLate exists), and a receiver of its own: a small HTTP server in a
# container on the Compose network of the installation, outside the project, that logs each request (time, method,
# path, body). It stays up when the installation stops. Pass, in this order:
# 1. with neither secrets/notify_url nor secrets/heartbeat_url, nothing leaves: for 10 minutes, collect stopped for
#    the second half (status/1 must show RoleDown inside that half, so an alert really fired), tcpdump in the network
#    namespace of maintain sees no TCP SYN (IPv4 or IPv6) and no UDP datagram to an address outside the project
#    network, loopback, link-local and multicast addresses, and bb_jobs_heartbeat_sent_total of maintain stays 0;
# 2. both files set (config env, docker compose up -d maintain): while the verdict is not `fail`, heartbeat_url gets
#    one GET each 5 min: over 20 minutes, each interval between two GETs, and from the start of the 20 minutes to the
#    first GET and from the last GET to their end, at most 300 s plus a margin of 30 s (3 ticks: maintain evaluates
#    its rules at each 10 s tick, docs/spec/flow.md#alerts), each interval between two GETs at least 300 s less that
#    margin, so 3 or 4 GETs; the verdict, sampled each minute of the 20 minutes, never says `fail` (a critical alert
#    in the window stops the heartbeat by design, so the window cannot be judged and the script says so);
# 3. none in `fail`: collect stopped until status/1 says `fail` (RoleDown), then 10 minutes in `fail`: 0 GETs;
# 4. none after `docker compose stop`: 10 minutes after it, 0 requests of any kind;
# 5. notify_url gets `firing` and `resolved` for BackupLate, by a drill on this installation: after a backup the
#    script sets `ended` of every `done` job row `backup` of the last 27 h 27 h back with its own SQL (maintain makes
#    its own daily backups, so there can be more than one), and checks with its own SQL that the newest `done` backup
#    row ended more than 26 h ago, so the rule (last successful backup over 26 h, docs/spec/flow.md#alerts) holds (a
#    backup that ends meanwhile is set back too, at most 3 passes); the firing body is a bigbrotr.notify/1 document
#    with its verdict, instance, version, since, value, fix and doc; then the script puts every row back and the alert
#    resolves.
#    The product has no switch for it. Each body is awaited for 10 min at most (maintain evaluates the rules at
#    each 10 s tick).
# Tools: docker, docker compose, jq, curl, tcpdump, nsenter, sudo, awk, gh, git, sha256sum.
# ACC_BACKUP: the backup folder, on another file system than ACC_WORK (docs/spec/deploy.md#backup).
set -eu
ACC_NAME=v0.3-alerts
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
ACC_BACKUP=${ACC_BACKUP:-/var/tmp/bigbrotr-acceptance/alerts}
need docker "docker compose" jq curl tcpdump nsenter sudo awk gh git sha256sum
candidate ""
sink=acc-alerts-sink
cleanup() { docker rm -f "$sink" > /dev/null 2>&1 || true; down_all; }
trap cleanup EXIT

install alerts; a=$DIR
rm -rf "$ACC_BACKUP"; mkdir -p "$ACC_BACKUP"
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$a/.env"
rm -f "$a/secrets/notify_url" "$a/secrets/heartbeat_url"
up "$a"
net=acc-alerts_default
subnets=$(docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' "$net")
test -n "$subnets" || acc_fail "no subnet for the network $net"
local_dst=""; for n in $subnets 127.0.0.0/8 ::1/128 fe80::/10 224.0.0.0/4 ff00::/8; do local_dst="$local_dst and not dst net $n"; done
cat > "$a/sink.py" <<'EOF'
import http.server, json, sys, time
class H(http.server.BaseHTTPRequestHandler):
    def log(self):
        n = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(n).decode("utf-8", "replace") if n else ""
        with open("/log/requests.tsv", "a") as f:
            f.write("%d\t%s\t%s\t%s\n" % (time.time(), self.command, self.path, body.replace("\n", " ")))
        self.send_response(200); self.end_headers()
    do_GET = do_POST = do_HEAD = log
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(("0.0.0.0", 8080), H).serve_forever()
EOF
: > "$a/requests.tsv"
docker rm -f "$sink" > /dev/null 2>&1 || true
docker run -d --name "$sink" --network "$net" --network-alias sink --user "$(id -u):$(id -g)" \
  -v "$a/sink.py:/sink.py:ro" -v "$a:/log" python:3-slim python3 /sink.py > /dev/null || acc_fail "the receiver did not start"
count() { awk -F '\t' -v a="$1" -v b="$2" -v m="$3" -v p="$4" '$1 >= a && $1 < b && $2 ~ m && $3 ~ p' "$a/requests.tsv" | wc -l; }
verdict() { bb "$a" status --json 2> /dev/null | jq -r '.verdict.state // empty'; }
wait_verdict() {  # wait_verdict WANT|!WANT SECONDS
  end=$(($(date +%s) + $2))
  while [ "$(date +%s)" -lt "$end" ]; do
    v=$(verdict)
    case $1 in !*) [ -n "$v" ] && [ "$v" != "${1#!}" ] && return 0 ;; *) [ "$v" = "$1" ] && return 0 ;; esac
    sleep 10
  done
  return 1
}
# maintain_metric NAME: the sum of the samples of NAME on the metrics port of maintain; `x` and exit 1 when the scrape
# fails or the page has no sample of NAME, so a missed scrape never reads as 0.
maintain_metric() {
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$(cd "$a" && docker compose ps -q maintain)" | awk '{ print $1 }')
  page=$(curl -fsS --max-time 10 "http://$ip:9467/metrics" 2> /dev/null) || { echo x; return 1; }
  printf '%s\n' "$page" | awk -v n="$1" '$1 == n || index($1, n "{") == 1 { seen = 1; s += $NF }
    END { if (seen) printf "%.0f\n", s; else { print "x"; exit 1 } }'
}

# 1. Neither file set: nothing leaves.
pid=$(docker inspect -f '{{.State.Pid}}' "$(cd "$a" && docker compose ps -q maintain)")
# A new TCP connection (SYN without ACK; for IPv6 the TCP header right after the fixed header) or any UDP datagram.
out="((ip and tcp[tcpflags] & tcp-syn != 0 and tcp[tcpflags] & tcp-ack == 0) or (ip6 and ip6[6] == 6 and ip6[53] & 0x12 == 0x02) or udp)$local_dst"
# shellcheck disable=SC2024 # the file is the script's own, written as the user; only tcpdump needs root
sudo timeout 600 nsenter -t "$pid" -n tcpdump -Q out -i any -nn -l "$out" > "$a/egress.txt" 2> "$a/tcpdump.err" &
dump=$!
sleep 300
(cd "$a" && docker compose stop collect > /dev/null 2>&1)
end=$(($(date +%s) + 290)); rd=0
while [ "$(date +%s)" -lt "$end" ]; do
  [ $rd = 1 ] || { bb "$a" status --json 2> /dev/null | jq -e '.alerts[]? | select(.name == "RoleDown")' > /dev/null && rd=1; }
  sleep 10
done
wait "$dump" || true
(cd "$a" && docker compose start collect > /dev/null 2>&1)
grep -q 'listening on' "$a/tcpdump.err" || { cat "$a/tcpdump.err" >&2; acc_fail "tcpdump did not listen in the network namespace of maintain"; }
[ $rd = 1 ] || acc_fail "RoleDown did not fire in the 5 minutes with collect stopped: the capture tested no alert"
if [ -s "$a/egress.txt" ]; then head -n 5 "$a/egress.txt" >&2; acc_fail "with neither alert target set, maintain opened a connection out of the host"; fi
hb=$(maintain_metric bb_jobs_heartbeat_sent_total) || acc_fail "bb_jobs_heartbeat_sent_total of maintain cannot be read (scrape failed or no sample)"
check "$hb" == 0 "with heartbeat_url not set, bb_jobs_heartbeat_sent_total of maintain"
[ "$(count 0 9999999999 . .)" -eq 0 ] || acc_fail "the receiver got a request with neither target set"
echo "$ACC_NAME: neither target set: no connection out of the host in 10 minutes, RoleDown included"

# 2. Both set: one GET each 5 min while the verdict is not fail.
(umask 077 && echo "http://sink:8080/notify" > "$a/secrets/notify_url" && echo "http://sink:8080/heartbeat" > "$a/secrets/heartbeat_url")
bb "$a" config env > /dev/null || acc_fail "config env with the alert targets failed"
{ (cd "$a" && docker compose up -d --wait maintain > /dev/null 2>&1); } || acc_fail "docker compose up -d maintain failed"
wait_verdict '!fail' 300 || acc_fail "the verdict stays fail after collect started again"
t0=$(date +%s)
while [ "$(date +%s)" -lt $((t0 + 1200)) ]; do
  t=$(date +%s); v=$(verdict)
  [ "$v" != fail ] || acc_fail "the verdict turned fail $((t - t0)) s into the 20-minute heartbeat window (a critical alert fired, so the heartbeat stops by design): the window cannot be judged, run again"
  sleep $(( t + 60 - $(date +%s) > 0 ? t + 60 - $(date +%s) : 0 ))
done
t1=$(date +%s)
awk -F '\t' -v a="$t0" -v b="$t1" '$1 >= a && $1 < b && $2 == "GET" && $3 ~ /^\/heartbeat/ { print $1 }' "$a/requests.tsv" > "$a/heartbeats.txt"
n=$(wc -l < "$a/heartbeats.txt")
echo "$ACC_NAME: heartbeat GETs in 20 minutes not in fail: $n"
[ "$n" -ge 3 ] || acc_fail "heartbeat_url got $n requests in 20 minutes (want one each 5 min)"
awk -v a="$t0" -v b="$t1" 'NR == 1 && $1 - a > 330 { printf "first GET %d s after the start\n", $1 - a; bad = 1 }
  NR > 1 { d = $1 - p; if (d < 270 || d > 330) { printf "interval %d s\n", d; bad = 1 } } { p = $1 }
  END { if (b - p > 330) { printf "last GET %d s before the end\n", b - p; bad = 1 }; exit bad }' "$a/heartbeats.txt" >&2 \
  || acc_fail "the heartbeat interval is not 5 min"

# 3. None in fail.
(cd "$a" && docker compose stop collect > /dev/null 2>&1)
wait_verdict fail 180 || acc_fail "the verdict did not turn fail with collect stopped (RoleDown)"
f0=$(date +%s); sleep 600; f1=$(date +%s)
[ "$(verdict)" = fail ] || acc_fail "the verdict left fail during the 10 minutes with collect stopped"
n=$(count "$f0" "$f1" GET '^/heartbeat')
[ "$n" -eq 0 ] || acc_fail "heartbeat_url got $n requests while the verdict was fail"
echo "$ACC_NAME: 0 heartbeat GETs in 10 minutes in fail"
(cd "$a" && docker compose start collect > /dev/null 2>&1)
wait_verdict '!fail' 300 || acc_fail "the verdict stays fail after collect started again"

# 4. None after docker compose stop.
(cd "$a" && docker compose stop > /dev/null 2>&1)
s0=$(date +%s); sleep 600; s1=$(date +%s)
n=$(count "$s0" "$s1" . .)
[ "$n" -eq 0 ] || acc_fail "the receiver got $n requests after docker compose stop"
echo "$ACC_NAME: 0 requests in 10 minutes after docker compose stop"
{ (cd "$a" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the stop failed"

# 5. BackupLate by a drill (docs/EXIT.md#v0.3 row 15): a backup, then the script sets `ended` of every `done` `backup`
#    job row of the last 27 h 27 h back with its own SQL (the rule reads the newest: docs/spec/flow.md#alerts), checks
#    that the newest `done` backup row ended more than 26 h ago, waits for the firing body, puts the rows back and
#    waits for the resolved body. drill.rows keeps "<id> <ended>" of each row set back.
bb "$a" backup run > /dev/null || acc_fail "backup run exited $?"
: > "$a/drill.rows"
restore_rows() {
  while read -r j e; do pg "$a" "UPDATE job SET ended = '$e'::timestamptz WHERE id = $j" > /dev/null || return 1; done < "$a/drill.rows"
}
trap 'restore_rows || true; cleanup' EXIT
k=0
while :; do
  pg "$a" "SELECT id, ended FROM job WHERE name = 'backup' AND state = 'done' AND ended > now() - interval '27 hours'
           ORDER BY id" > "$a/drill.new" || acc_fail "the backup job rows cannot be read"
  [ -s "$a/drill.rows" ] || [ -s "$a/drill.new" ] || acc_fail "backup run left no done job row 'backup' (docs/spec/data.md#postgresql)"
  cat "$a/drill.new" >> "$a/drill.rows"
  ids=$(awk '{ print $1 }' "$a/drill.new" | paste -sd, -)
  if [ -n "$ids" ]; then
    pg "$a" "UPDATE job SET ended = ended - interval '27 hours' WHERE id IN ($ids)" > /dev/null || acc_fail "the drill could not set the backup job rows back"
  fi
  late=$(pg "$a" "SELECT coalesce(max(ended) < now() - interval '26 hours', false) FROM job WHERE name = 'backup' AND state = 'done'") \
    || acc_fail "the backup job rows cannot be read"
  [ "$late" = t ] && break
  k=$((k + 1)); [ "$k" -lt 3 ] || acc_fail "after 3 passes the newest done backup job row still ended less than 26 h ago"
done
echo "$ACC_NAME: $(grep -c . "$a/drill.rows") done backup job rows set 27 h back; the newest ended more than 26 h ago"
notified() {  # notified TYPE SECONDS: the first bigbrotr.notify/1 body of BackupLate with that type, within SECONDS
  end=$(($(date +%s) + $2))
  while [ "$(date +%s)" -lt "$end" ]; do
    b=$(awk -F '\t' '$2 == "POST" && $3 ~ /^\/notify/ { print $4 }' "$a/requests.tsv" \
      | jq -c --arg t "$1" 'select(.format == "bigbrotr.notify/1" and .alert == "BackupLate" and .type == $t)' 2> /dev/null | head -n 1)
    [ -n "$b" ] && { echo "$b"; return 0; }
    sleep 15
  done
  return 1
}
fired=$(notified firing 600) || acc_fail "notify_url got no firing BackupLate within 10 min of the backup rows set 27 h back"
echo "$fired" | jq -e '(.verdict | IN("warn", "fail")) and (.instance | length) > 0 and (.bigbrotr | length) > 0
  and (.since | length) > 0 and (.value | length) > 0 and (.fix | length) > 0 and (.doc | length) > 0' > /dev/null \
  || acc_fail "the firing BackupLate body is not a full bigbrotr.notify/1 document"
restore_rows || acc_fail "the drill could not put the backup job rows back"
trap cleanup EXIT
notified resolved 600 > /dev/null || acc_fail "notify_url got no resolved BackupLate within 10 min of the backup rows put back"
echo "$ACC_NAME: notify_url got firing and resolved for BackupLate"
