#!/bin/sh
# v0.1 exit, row 3 of docs/EXIT.md#v0.1, on the staging stack: scrub computes the id and verifies the signature of every stored event again (no --sample): 0 bad.
set -eu
BB=${BB:-docker compose -p bigbrotr-staging exec -T collect bigbrotr}  # the staging stack
n=$($BB doctor --json | jq -e '.data.events')
$BB scrub --json | jq -e --argjson n "$n" '.checked >= $n and $n > 0 and .bad == 0' > /dev/null
