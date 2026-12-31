#!/bin/sh
# Do the alerts and the heartbeat leave the host, and nothing else? One installation with a backup target, and a small
# HTTP server beside it that keeps each request. About 1 h 10 min. In this order:
# 1. with no notify_url and no heartbeat_url, tcpdump in the network of maintain sees no new connection and no datagram
#    out of the host for 10 min, in which RoleDown fires, and the receiver gets nothing;
# 2. with both, one GET each 5 min (270 to 330 s) on heartbeat_url while the verdict is not `fail`, for 20 min;
# 3. none for 10 min in `fail` (collect stopped);
# 4. no request of any kind for 10 min after `docker compose stop`;
# 5. notify_url gets a whole `firing` and then a `resolved` body of BackupLate. The product has no switch for it, so
#    the script moves the end of the backup jobs 27 h back in PostgreSQL, and puts it right again.
# Tools: docker, docker compose, jq, curl, tcpdump, nsenter, sudo, awk, gh, git, sha256sum.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq curl tcpdump nsenter sudo awk gh git sha256sum
# shellcheck disable=SC2119 # no argument: the artefact of the commit under test
candidate
backup_folder 10
sink=acc-alerts-sink
cleanup() { docker rm -f "$sink" > /dev/null 2>&1 || true; down_all; }
trap cleanup EXIT

install alerts; a=$DIR
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$BACKUP|" "$a/.env"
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
    do_GET = do_POST = do_HEAD = do_PUT = do_PATCH = do_DELETE = do_OPTIONS = log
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
# 1. Neither file set: nothing leaves.
pid=$(docker inspect -f '{{.State.Pid}}' "$(cid "$a" maintain)")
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
[ "$(count 0 9999999999 . .)" -eq 0 ] || acc_fail "the receiver got a request with neither target set"
echo "$ACC_NAME: neither target set: no connection out of the host in 10 minutes, RoleDown included"

# 2. Both set: one request (a GET) each 5 min while the verdict is not fail.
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
# Every request on the path counts, whatever its method, and each must be a GET.
awk -F '\t' -v a="$t0" -v b="$t1" '$1 >= a && $1 < b && $3 ~ /^\/heartbeat/ { print $1 "\t" $2 }' "$a/requests.tsv" > "$a/heartbeats.tsv"
cut -f1 "$a/heartbeats.tsv" > "$a/heartbeats.txt"
n=$(wc -l < "$a/heartbeats.txt")
echo "$ACC_NAME: heartbeat requests in 20 minutes not in fail: $n"
other=$(awk -F '\t' '$2 != "GET"' "$a/heartbeats.tsv" | wc -l)
[ "$other" -eq 0 ] || acc_fail "heartbeat_url got $other requests that are not GET in the 20 minutes"
[ "$n" -ge 3 ] || acc_fail "heartbeat_url got $n requests in 20 minutes (want one each 5 min)"
awk -v a="$t0" -v b="$t1" 'NR == 1 && $1 - a > 330 { printf "first request %d s after the start\n", $1 - a; bad = 1 }
  NR > 1 { d = $1 - p; if (d < 270 || d > 330) { printf "interval %d s\n", d; bad = 1 } } { p = $1 }
  END { if (b - p > 330) { printf "last request %d s before the end\n", b - p; bad = 1 }; exit bad }' "$a/heartbeats.txt" >&2 \
  || acc_fail "the heartbeat interval is not 5 min"

# 3. None in fail.
(cd "$a" && docker compose stop collect > /dev/null 2>&1)
wait_verdict fail 180 || acc_fail "the verdict did not turn fail with collect stopped (RoleDown)"
f0=$(date +%s); sleep 600; f1=$(date +%s)
[ "$(verdict)" = fail ] || acc_fail "the verdict left fail during the 10 minutes with collect stopped"
n=$(count "$f0" "$f1" . '^/heartbeat')
[ "$n" -eq 0 ] || acc_fail "heartbeat_url got $n requests (any method) while the verdict was fail"
echo "$ACC_NAME: 0 heartbeat requests in 10 minutes in fail"
(cd "$a" && docker compose start collect > /dev/null 2>&1)
wait_verdict '!fail' 300 || acc_fail "the verdict stays fail after collect started again"

# 4. None after docker compose stop.
(cd "$a" && docker compose stop > /dev/null 2>&1)
s0=$(date +%s); sleep 600; s1=$(date +%s)
n=$(count "$s0" "$s1" . .)
[ "$n" -eq 0 ] || acc_fail "the receiver got $n requests after docker compose stop"
echo "$ACC_NAME: 0 requests in 10 minutes after docker compose stop"
{ (cd "$a" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the stop failed"

# 5. BackupLate: every done backup of the last 27 h goes 27 h back, because maintain makes its own too, until the newest
#    ended over 26 h ago, which is the rule (docs/spec/flow.md#alerts). drill.rows keeps what each row was.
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
notified() {  # notified TYPE SECONDS [SINCE]: the first bigbrotr.notify/1 body of BackupLate with that type, received at
  # or after SINCE (Unix s, default 0), within SECONDS
  end=$(($(date +%s) + $2))
  while [ "$(date +%s)" -lt "$end" ]; do
    b=$(awk -F '\t' -v s="${3:-0}" '$1 >= s && $2 == "POST" && $3 ~ /^\/notify/ { print $4 }' "$a/requests.tsv" \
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
back=$(date +%s)
restore_rows || acc_fail "the drill could not put the backup job rows back"
trap cleanup EXIT
notified resolved 600 "$back" > /dev/null || acc_fail "notify_url got no resolved BackupLate within 10 min of the backup rows put back"
echo "$ACC_NAME: notify_url got firing and resolved for BackupLate"
