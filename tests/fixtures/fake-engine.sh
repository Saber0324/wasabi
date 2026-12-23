#!/bin/bash
# A stand-in for `podman`, used by the integration tests. Each "container" is a directory under
# $FAKE_STATE/c/<name> and "programs" are shell scripts, so the tests can exercise timeouts,
# limits, queueing and cleanup without gVisor. Every start and removal is logged to $FAKE_STATE/log.
set -u
state=${FAKE_STATE:?FAKE_STATE is not set}
[[ ${1:-} == --cgroup-manager=* ]] && shift
cmd=${1:-}
shift || true
case $cmd in
  image)    # image exists <image>
    [[ $2 == *missing* ]] && exit 1
    grep -qxF "$2" "$state/uninstalled" 2>/dev/null && exit 1
    exit 0 ;;
  run)
    name=""
    for a in "$@"; do [[ $a == --name=* ]] && name=${a#--name=}; done
    image=${@: -2:1}   # the last argument is the sleep lifetime
    [[ $image == *slowstart* ]] && sleep 3
    if [[ $image == *brokenstart* ]]; then echo "Error: fake start failure" >&2; exit 125; fi
    mkdir -p "$state/c/$name/work" "$state/c/$name/tmp"
    echo "start $name" >> "$state/log"
    exit 0 ;;
  exec)     # exec -i <name> <command...>
    shift
    name=$1; shift
    dir="$state/c/$name"
    [[ -d $dir ]] || { echo "Error: no such container $name" >&2; exit 125; }
    args=()
    # Placeholders first: the state directory itself may live under /tmp.
    for a in "$@"; do
      a=${a//\/work\//@W@}; a=${a//\/tmp\//@T@}
      args+=("${a//@W@/$dir/work/}"); args[-1]=${args[-1]//@T@/$dir/tmp/}
    done
    cd "$dir/work" && exec "${args[@]}" ;;
  rm)       # rm -f -t 0 <name>
    name=${@: -1}
    echo "rm $name" >> "$state/log"
    rm -rf "$state/c/$name"
    exit 0 ;;
esac
exit 0
