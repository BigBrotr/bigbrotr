#!/bin/sh
# bigbrotr · the commands of this installation · made by `bigbrotr apply` @version@
# A command that writes, or needs a secret or a file of this folder, starts a container of its own. Every other word runs
# in the service reader, which stays up. It works from any folder.
name=$0
case $name in "$(command -v bigbrotr)") name=bigbrotr ;; esac
cd "$(dirname "$(readlink -f "$0")")" || exit 1
project=${COMPOSE_PROJECT_NAME:-$(sed -n 's/^name: //p' compose.yaml | head -n 1)}
export BIGBROTR_NAME="$name"

# The service reader: whether it runs, which apply it is of, and the folder of its installation.
reader=$project-reader-1
state=$(docker inspect --type container --format \
  '{{.State.Status}} {{index .Config.Labels "bigbrotr.applied"}}|{{index .Config.Labels "com.docker.compose.project.working_dir"}}' \
  "$reader" 2>/dev/null)
folder=${state#*|}
if [ -n "$folder" ] && [ -d "$folder" ] && ! [ "$folder" -ef . ]; then
  cat >&2 <<END
error: another installation, in $folder, has the same name: $project
Docker Compose would replace its containers with those of this folder.
ways forward:
    write another name in bigbrotr.toml of this folder, in [machine]: project = "${project}2"
    then: COMPOSE_PROJECT_NAME=${project}2 $name apply --moved
nothing was changed
END
  exit 2
fi

# Ends the command with this one: at Ctrl-C, at a kill and when the terminal closes. It touches only what it started.
ended() {
  trap '' HUP INT TERM
  if [ -n "$own" ]; then
    docker stop -s INT -t 120 "$own" >/dev/null 2>&1 || kill "$started"
    wait "$started"
    docker rm --force "$own" >/dev/null 2>&1
  else
    kill "$started"
  fi
  exit "$1"
}
own=
started=
trap 'ended 129' HUP
trap 'ended 130' INT
trap 'ended 143' TERM

words=
reads=
value=
starts=yes
for word; do
  # the value of a global option is no word of the command
  if [ -n "$value" ]; then
    value=
    continue
  fi
  case $word in
    -h|--help|-V|--version) reads=yes starts=; break ;;
    @not_with@|-[!-]*c*) reads=no ;;
    --color) value=1 ;;
    --no-start) starts= ;;
    -*) ;;
    *) words="$words$word " ;;
  esac
done
case $words in @own@) ;; *) reads=${reads:-yes} ;; esac

# The container is the one of the last apply.
last=$(sed -n 's/^reader //p' deploy/settings/applied 2>/dev/null)
if [ "$reads" = yes ] && [ "${state%%|*}" = "running $last" ] && way=$(mktemp -d) && mkfifo "$way/in"; then
  # The program ends when its stdin does, and that is open as long as this shell is there: also a kill -9 ends both.
  exec 3<>"$way/in" 4<"$way/in"
  rm -r "$way"
  terminals=
  if [ -t 1 ]; then
    terminals=1
    [ -n "$COLUMNS" ] || COLUMNS=$(stty size 2>/dev/null </dev/tty | cut -d ' ' -f 2)
    export COLUMNS
  fi
  [ -t 2 ] && terminals=${terminals}2
  cmp -s bigbrotr.toml deploy/config/bigbrotr.toml || export @edited@=1
  docker exec -i -e BIGBROTR_TERMINALS="$terminals" -e BIGBROTR_NAME -e @edited@ -e LANG -e LC_ALL -e LC_CTYPE \
    -e TERM -e NO_COLOR -e COLUMNS "$reader" bigbrotr "$@" <&4 3>&- 4<&- &
  started=$!
  wait "$started"
  code=$?
  if [ "$code" = 137 ]; then
    cat >&2 <<END
error: the service reader ended this read: its answer did not fit in the memory of that service, or the service stopped
ways forward:
    docker compose run --rm cli COMMAND   the same command in a container of its own, which has no such limit
END
  fi
  exit "$code"
fi

# A command in a container of its own, with the terminal and the input of this one: a shell gives a command behind &
# an empty stdin, so that of the person has a second number. A caller that has closed its own gets an empty one.
{ true 5<&0; } 2>/dev/null || exec </dev/null
exec 5<&0
in_own() {
  own=$project-cli-run-$$-$(date +%s)
  docker compose --progress quiet run --rm --name "$own" -e BIGBROTR_NAME -e BIGBROTR_COMPOSE ${data:+-v "$data:$data"} \
    ${copies:+-v "$copies:$copies"} ${owner:+--user "$owner"} cli "$@" <&5 5<&- &
  started=$!
  wait "$started"
}

data=
copies=
owner=
case $words in
  'apply '*)
    # Who has secrets/ has the installation: compose.yaml still names the one before.
    owner=$(stat -c %u:%g secrets 2>/dev/null)
    case $owner in 0:*) owner= ;; esac
    # A folder that bigbrotr.toml names for the first time: compose.yaml does not give it to the command yet.
    value() { sed -n "s|^[[:space:]]*$1[[:space:]]*=[[:space:]]*[\"']$2\(/[^\"':]*\)[\"'].*|\1|p" bigbrotr.toml | head -n 1; }
    data=$(value data '')
    [ -d "$data" ] || data=
    copies=$(value to 'file://')
    [ -d "$copies" ] || copies=
    ;;
  # Nothing else has started the engines of a folder that waits for its restore.
  'restore '*) docker compose --progress quiet up -d --wait clickhouse postgres || exit 1 ;;
  # No container sees which Compose made it: doctor warns of one that is too old.
  'doctor '*) BIGBROTR_COMPOSE=$(docker compose version --short 2>/dev/null); export BIGBROTR_COMPOSE ;;
esac
in_own "$@"
code=$?
case $words in
  'apply '*)
    if [ "$code" = 0 ] && [ -n "$starts" ]; then
      trap - HUP INT TERM
      docker compose up -d --remove-orphans
      code=$?
      [ "$code" = 0 ] || cat >&2 <<END
when a port is allocated already, or a pool overlaps, another program of this host has it:
    write another port in [serve], or sql_port or edge_subnet in [machine], in bigbrotr.toml
    $name apply
END
    fi
    ;;
esac
exit "$code"
