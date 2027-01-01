#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch"
export XDG_DATA_HOME="$scratch/data"
cd "$scratch"

run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

run wsp config set git.branch.my_branch.remote upstream
run wsp config get git.branch.my_branch.remote
run cat "$XDG_DATA_HOME/wsp/config.yaml"
