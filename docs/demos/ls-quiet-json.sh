#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -r -- "$scratch"' EXIT
export HOME="$scratch" XDG_DATA_HOME="$scratch/data"
cd "$scratch"
"$wsp" new demo --empty >/dev/null 2>&1

run() {
    printf '\n$ wsp %s\n' "$*"
    local status=0
    "$wsp" "$@" || status=$?
    printf 'exit %s\n' "$status"
    sleep 1
}

run ls --quiet
run --json ls --quiet
run ls --quiet --json
