#!/bin/sh
# BigBrotr in a new folder, with one line:
#   curl -fsSL https://bigbrotr.com/install | sh
#   curl -fsSL https://bigbrotr.com/install | sh -s -- FOLDER --yes       a folder, then flags of init: both can be left out
#   curl -fsSL https://bigbrotr.com/install | BIGBROTR_VERSION=0.1.0 sh   another release than that of this file
# It checks this host, makes the folder, runs init in it, and starts the services after a yes; --yes is one, and with
# --no-start it starts nothing. It installs no Docker, and asks for no sudo.
# All of it is one function that the last line calls, so a download that was cut runs nothing.
main() {
  export LC_ALL=C
  oldest_docker=27 oldest_compose=2.29.4
  line='curl -fsSL https://bigbrotr.com/install | sh'
  packages='the packages of Docker in the place of those of the system: https://docs.docker.com/engine/install/'
  # no SENTENCE REPAIR: the end. The folder is made after the last call.
  no() {
    printf 'error: %s\nways forward:\n  %s\nnothing was written\n' "$1" "$2" >&2
    exit 1
  }
  # older A B: the version A comes before B.
  older() {
    [ "$(printf '%s\n%s\n' "${1#v}" "$2" | sort -t . -k 1,1n -k 2,2n -k 3,3n | head -n 1)" != "$2" ]
  }

  version=${BIGBROTR_VERSION:-0.1.0}
  case .$version. in *[!0-9.]* | *..* | *.*.*.*.*.*) version= ;; *.*.*.*.*) ;; *) version= ;; esac
  [ "$version" ] || no "BIGBROTR_VERSION is no version of a release" "${line% sh} BIGBROTR_VERSION=0.1.0 sh"
  [ "$(uname -s)" = Linux ] || no "this line is for Linux, and on a Mac or on Windows BigBrotr is only to try" \
    "the same by hand: https://bigbrotr.com/docs/${version%.*}/install#by-hand"

  command -v docker > /dev/null || no "this host has no Docker" "curl -fsSL https://get.docker.com | sudo sh"
  own='unset DOCKER_HOST DOCKER_CONTEXT; docker context use default'
  host=$(docker context inspect --format '{{.Endpoints.docker.Host}}' 2> /dev/null) || host= # a call that failed names no host
  case $host in '' | unix://*) ;; *) no "Docker is on another host here ($host), and would make the folder there" "$own" ;; esac
  server=$(docker info --format '{{.ServerVersion}} {{.SecurityOptions}}' 2> /dev/null) || server= # nor a version
  docker=${server%% *}
  if [ -z "$docker" ]; then
    why=$(docker info --format '{{.ServerVersion}}' 2>&1 > /dev/null | tail -n 1)
    is=$(docker --version 2>&1 | tr -s '\r\n' ' ')
    is=${is# } # such a hint can begin with an empty line
    case $is in # a warning can stand before the version
      *'podman version '*) no "docker is podman on this host, and BigBrotr needs Docker" "$packages" ;;
      *'Docker version '*) ;;
      *) no "docker is not Docker on this host, and says: ${is% }" "what it says, or Docker itself: https://docs.docker.com/engine/install/" ;;
    esac
    # shellcheck disable=SC2016 # the shell of the reader fills it in
    case $why in *'permission denied while trying to connect'*) no "you may not use Docker" \
      'sudo usermod -aG docker "$USER"   # then log in again; it gives you the rights of root' ;; esac
    case $host in
      unix:///var/run/docker.sock) no "Docker does not answer: $why" "sudo systemctl start docker" ;;
      '') no "Docker does not answer: $why" "$own" ;;
      *) no "Docker does not answer: $why" "start the Docker of that address, or take the one of this host: $own" ;;
    esac
  fi
  older "$docker" $oldest_docker && no "Docker is $docker, and BigBrotr needs $oldest_docker or newer" "$packages"
  compose=$(docker compose version --short 2> /dev/null) || no "Docker has no Compose plugin" "$packages"
  older "$compose" $oldest_compose &&
    no "the Compose plugin is $compose, and BigBrotr needs $oldest_compose or newer" "$packages"
  case $server in
    *name=rootless* | *name=userns*) no "init cannot write your files in a rootless Docker, or in one with userns-remap" \
      "an ordinary Docker: https://docs.docker.com/engine/install/" ;;
    *name=selinux*) no "SELinux keeps the containers of this Docker out of your folders" "$packages" ;;
  esac

  folder=bigbrotr
  case ${1:--} in -*) ;; *) folder=$1 && shift ;; esac
  case $folder in /*) ;; *) folder=$PWD/$folder ;; esac
  input=/dev/tty terminal=-it
  if ! (: < /dev/tty) 2> /dev/null; then
    [ $# -gt 0 ] || no "init has no terminal to ask its questions on, so it needs its flags" "$line -s -- --yes"
    input=/dev/null terminal=
  fi
  other="another folder: $line -s -- FOLDER"
  case $folder in *:*) no "Docker takes no folder with a colon in its path: $folder" "$other" ;; esac
  made=
  if [ ! -d "$folder" ]; then
    [ ! -L "$folder" ] || no "$folder is a link, and there is no folder behind it" "$other"
    made=$(mkdir "$folder" 2>&1) || no "$folder cannot be made: ${made##*: }" "$other"
    made=yes
  elif [ ! -r "$folder" ] || [ ! -w "$folder" ] || [ ! -x "$folder" ]; then
    no "you may not write in $folder" "$other"
  elif [ -f "$folder/bigbrotr.toml" ]; then
    no "$folder has an installation already" "go on with it, in that folder: docker compose up -d; or $other"
  elif [ -n "$(find "$folder/." ! -name . -prune)" ]; then
    no "$folder is not empty" "$other"
  fi
  case $folder/ in */../*) folder=$(cd -P "$folder" && pwd) ;; esac # Docker takes the .. after a link for another folder
  [ "$(id -u)" != 0 ] || chown 65532:65532 "$folder" # no service runs as root: this is the user of the image

  # What the flags say of the start, and the folders outside of this one that they name: init sees no other.
  start=ask before=
  set -- "ghcr.io/bigbrotr/bigbrotr:$version" init "$@"
  for flag; do
    case $flag in
      --yes) [ $start = no ] || start=yes ;;
      --no-start | --restore | --restore=*) start=no ;;
    esac
    named=
    case $before in --data | --backup | --restore) named=$flag ;; esac
    case $flag in --data=* | --backup=* | --restore=*) named=${flag#*=} ;; esac
    before=$flag named=${named#file://}
    case $named in /*) [ ! -d "$named" ] || set -- -v "$named:$named" "$@" ;; esac
  done

  trap : INT # Ctrl-C ends docker, and the lines after it run
  # shellcheck disable=SC2086 # no word at all without a terminal
  docker run --rm $terminal --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$folder:/run/bigbrotr" -w /run/bigbrotr \
    "$@" < $input
  code=$?
  [ -z "$made" ] || rmdir "$folder" 2> /dev/null # it is empty when init wrote nothing
  [ $code = 0 ] && [ -f "$folder/bigbrotr.toml" ] || exit $code # also --help
  cd "$folder" || exit
  # later: nothing starts now, and the lines of init are for that folder.
  later() {
    printf '\ntype that in its folder: cd %s\n' "$folder"
    exit 0
  }
  [ $start != no ] || later
  # A backup whose login a person has yet to write: init has said so.
  ! grep -q '^  backup_credentials: ' compose.yaml || [ -e secrets/backup_credentials ] || later
  if [ $start = ask ]; then
    [ "$terminal" ] || later
    printf '\nStart it now? [Y/n] '
    read -r answer < /dev/tty || later
    case $answer in '' | [Yy]*) ;; *) later ;; esac
  fi
  docker compose up -d --remove-orphans || {
    printf 'when a port is allocated already, or a pool overlaps, another program of this host has it:\n' >&2
    printf '    cd %s\n    write another port in [serve], or sql_port or edge_subnet in [machine], in bigbrotr.toml\n' "$folder" >&2
    printf '    ./bigbrotr apply\n' >&2
    exit 1
  }
  ./bigbrotr login-link
}
{ main "$@"; }
