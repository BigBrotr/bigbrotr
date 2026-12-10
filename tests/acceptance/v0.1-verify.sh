#!/bin/sh
# v0.1 exit: the verification chain (docs/spec/collect.md#verification, R-20, R-26) gives the held-out verdict for every message of
# tests/acceptance/data/v0.1-events.jsonl: "admit", or the reason of the rejection. One JSON object per line:
# name, raw_b64 (the exact bytes of the event as a relay sends it), want. Signed with a test key used nowhere else.
# The test `vectors` of bigbrotr-core reads this file and prints "vectors: <checked> checked, <wrong> wrong";
# it must check every line.
set -eu
lines=$(grep -c . tests/acceptance/data/v0.1-events.jsonl)
out=$(cargo test --locked -q -p bigbrotr-core --test vectors -- --nocapture 2>&1) || { echo "$out" | tail -n 20; exit 1; }
echo "$out" | grep -qx "vectors: $lines checked, 0 wrong"
