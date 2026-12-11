#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -r -- "$scratch"' EXIT
export XDG_DATA_HOME="$scratch/data"
cd "$scratch"
"$wsp" config set workspaces-dir "$scratch/workspaces" >/dev/null
"$wsp" config set branch-prefix demo >/dev/null
"$wsp" new demo --empty >/dev/null 2>&1
cd "$scratch/workspaces/demo"

run() {
    printf '\n$ wsp %s\n' "$*"
    "$wsp" "$@"
    sleep 1
}

run settings set clone.protocol ssh
run config set sync-strategy merge
run config --global get sync-strategy
