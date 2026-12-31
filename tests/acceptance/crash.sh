#!/bin/sh
# Does an acknowledged epoch survive when the power goes? The power-cut test, on ext4 and xfs, with its controls.
#   sh tests/acceptance/crash.sh
# Tools: git, docker.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need git docker

tests/load/power-cut/run > "$ACC_WORK/power-cut.log" 2>&1 || { tail -n 20 "$ACC_WORK/power-cut.log" >&2; acc_fail "a power cut lost a row of an acknowledged epoch, or a control lost none"; }
echo "$ACC_NAME: the power-cut test passes"
