#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch"
export XDG_DATA_HOME="$scratch/data"
cd "$scratch"
"$wsp" config set workspaces-dir "$scratch/workspaces" >/dev/null
"$wsp" config set hints false >/dev/null

run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

run wsp config set agent-md false
run wsp new demo --empty
run ls -A "$scratch/workspaces/demo"
run wsp rename demo renamed
run ls -A "$scratch/workspaces/renamed"
