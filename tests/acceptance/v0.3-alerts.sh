#!/bin/sh
# v0.3 exit, row 15 of docs/EXIT.md#v0.3: alerts leave the host (docs/spec/deploy.md#monitoring). One installation of
# the build with a file:// backup target (so BackupLate exists), and a receiver of its own: a small HTTP server in a
# container on the Compose network of the installation, outside the project, that logs each request (time, method,
# path, body). It stays up when the installation stops. Pass, in this order:
# 1. with neither secrets/notify_url nor secrets/heartbeat_url, nothing leaves: for 10 minutes, collect stopped for
#    the second half (RoleDown fires), tcpdump in the network namespace of maintain sees no TCP SYN to an address
#    outside the project network, and bb_jobs_heartbeat_sent_total of maintain stays 0;
# 2. both files set (config env, docker compose up -d maintain): while the verdict is not `fail`, heartbeat_url gets
#    one GET each 5 min: over 20 minutes, at least 3 requests, each interval 300 s within one tick of 30 s
#    (the 3-tick clock of maintain);
# 3. none in `fail`: collect stopped until status/1 says `fail` (RoleDown), then 10 minutes in `fail`: 0 GETs;
# 4. none after `docker compose stop`: 10 minutes after it, 0 requests of any kind;
# 5. notify_url gets `firing` and `resolved` for a forced BackupLate: a bigbrotr.notify/1 body with type firing,
#    alert BackupLate, its verdict, instance, version, since, value, fix and doc; then `backup run`, and within 5 min
#    the same alert with type resolved.
# Step 5 has no defined way to force the alert: BackupLate fires 26 h after the target is set with no backup
# (docs/spec/flow.md#alerts), and the specification names no clock or test switch of a release build. The script
# waits BACKUP_LATE_WAIT seconds (default 600) for the firing body, then fails with that line.
# ACC_BACKUP: the backup folder, on another file system than ACC_WORK (docs/spec/deploy.md#backup).
set -eu
ACC_NAME=v0.3-alerts
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
ACC_BACKUP=${ACC_BACKUP:-/var/tmp/bigbrotr-acceptance/alerts}
{ command -v tcpdump > /dev/null && command -v nsenter > /dev/null; } || acc_fail "tcpdump and nsenter are needed on the host"
candidate
sink=acc-alerts-sink
cleanup() { docker rm -f "$sink" > /dev/null 2>&1 || true; down_all; }
trap cleanup EXIT

install alerts; a=$DIR
rm -rf "$ACC_BACKUP"; mkdir -p "$ACC_BACKUP"
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$a/.env"
rm -f "$a/secrets/notify_url" "$a/secrets/heartbeat_url"
up "$a"
net=acc-alerts_default
subnet=$(docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' "$net" | awk '{ print $1 }')
test -n "$subnet" || acc_fail "no subnet for the network $net"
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
maintain_metric() {
  ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$(cd "$a" && docker compose ps -q maintain)" | awk '{ print $1 }')
  curl -fsS --max-time 10 "http://$ip:9467/metrics" | awk -v n="$1" '$1 == n || index($1, n "{") == 1 { s += $NF } END { printf "%.0f\n", s }'
}

# 1. Neither file set: nothing leaves.
pid=$(docker inspect -f '{{.State.Pid}}' "$(cd "$a" && docker compose ps -q maintain)")
# shellcheck disable=SC2024 # the file is the script's own, written as the user; only tcpdump needs root
sudo timeout 600 nsenter -t "$pid" -n tcpdump -i any -nn -l "tcp[tcpflags] & tcp-syn != 0 and tcp[tcpflags] & tcp-ack == 0 and not dst net $subnet and not dst net 127.0.0.0/8" \
  > "$a/egress.txt" 2> /dev/null &
dump=$!
sleep 300
(cd "$a" && docker compose stop collect > /dev/null 2>&1)
sleep 300
wait "$dump" || true
(cd "$a" && docker compose start collect > /dev/null 2>&1)
if [ -s "$a/egress.txt" ]; then head -n 5 "$a/egress.txt" >&2; acc_fail "with neither alert target set, maintain opened a connection out of the host"; fi
[ "$(maintain_metric bb_jobs_heartbeat_sent_total)" = 0 ] || acc_fail "with heartbeat_url not set, bb_jobs_heartbeat_sent_total is above 0"
[ "$(count 0 9999999999 . .)" -eq 0 ] || acc_fail "the receiver got a request with neither target set"
echo "$ACC_NAME: neither target set: no connection out of the host in 10 minutes, RoleDown included"

# 2. Both set: one GET each 5 min while the verdict is not fail.
(umask 077 && echo "http://sink:8080/notify" > "$a/secrets/notify_url" && echo "http://sink:8080/heartbeat" > "$a/secrets/heartbeat_url")
bb "$a" config env > /dev/null || acc_fail "config env with the alert targets failed"
{ (cd "$a" && docker compose up -d --wait maintain > /dev/null 2>&1); } || acc_fail "docker compose up -d maintain failed"
wait_verdict '!fail' 300 || acc_fail "the verdict stays fail after collect started again"
t0=$(date +%s); sleep 1200; t1=$(date +%s)
awk -F '\t' -v a="$t0" -v b="$t1" '$1 >= a && $1 < b && $2 == "GET" && $3 ~ /^\/heartbeat/ { print $1 }' "$a/requests.tsv" > "$a/heartbeats.txt"
n=$(wc -l < "$a/heartbeats.txt")
echo "$ACC_NAME: heartbeat GETs in 20 minutes not in fail: $n"
[ "$n" -ge 3 ] || acc_fail "heartbeat_url got $n requests in 20 minutes (want one each 5 min)"
awk 'NR > 1 { d = $1 - p; if (d < 270 || d > 330) { printf "interval %d s\n", d; bad = 1 } } { p = $1 } END { exit bad }' "$a/heartbeats.txt" \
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

# 5. A forced BackupLate: firing, then resolved.
end=$(($(date +%s) + ${BACKUP_LATE_WAIT:-600}))
fired=""
while [ "$(date +%s)" -lt "$end" ]; do
  fired=$(awk -F '\t' '$2 == "POST" && $3 ~ /^\/notify/ { print $4 }' "$a/requests.tsv" \
    | jq -c 'select(.alert == "BackupLate" and .type == "firing")' 2> /dev/null | head -n 1)
  [ -n "$fired" ] && break
  sleep 15
done
test -n "$fired" || acc_fail "notify_url got no firing BackupLate: the specification defines no way to force BackupLate in a release build (it fires 26 h after the target is set with no backup)"
echo "$fired" | jq -e '.format == "bigbrotr.notify/1" and (.verdict | IN("warn", "fail")) and (.instance | length) > 0
  and (.bigbrotr | length) > 0 and (.since | length) > 0 and (.value | length) > 0 and (.fix | length) > 0 and (.doc | length) > 0' > /dev/null \
  || acc_fail "the firing BackupLate body is not a full bigbrotr.notify/1 document"
bb "$a" backup run > /dev/null || acc_fail "backup run exited $?"
end=$(($(date +%s) + 300)); resolved=""
while [ "$(date +%s)" -lt "$end" ]; do
  resolved=$(awk -F '\t' '$2 == "POST" && $3 ~ /^\/notify/ { print $4 }' "$a/requests.tsv" \
    | jq -c 'select(.format == "bigbrotr.notify/1" and .alert == "BackupLate" and .type == "resolved")' 2> /dev/null | head -n 1)
  [ -n "$resolved" ] && break
  sleep 15
done
test -n "$resolved" || acc_fail "notify_url got no resolved BackupLate within 5 min of backup run"
echo "$ACC_NAME: notify_url got firing and resolved for BackupLate"
