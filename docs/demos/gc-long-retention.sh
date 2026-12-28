#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -r -- "$scratch"' EXIT
export HOME="$scratch" XDG_DATA_HOME="$scratch/data"
cd "$scratch"
"$wsp" config set branch-prefix demo >/dev/null
"$wsp" new old --empty >/dev/null 2>&1

run() {
    printf '\n$ wsp %s\n' "$*"
    "$wsp" "$@"
    sleep 1
}

run config set gc.retention-days 4294967295
run rm old --yes
run ls --removed
