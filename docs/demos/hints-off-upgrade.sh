#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch"
export XDG_DATA_HOME="$scratch/data"
cd "$scratch"
"$wsp" config ls >/dev/null 2>&1

run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

run wsp config set hints false
printf '\n# the last run was wsp 0.20.0\n'
echo 0.20.0 > "$XDG_DATA_HOME/wsp/last-version"
run wsp config get hints
printf '\n# with hints on, the same upgrade is announced\n'
"$wsp" config set hints true >/dev/null 2>&1
echo 0.20.0 > "$XDG_DATA_HOME/wsp/last-version"
run wsp config get hints
