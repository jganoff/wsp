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

printf '\n$ wsp skill show wsp-manage | grep -E "^wsp (describe|exec|skill|repo setup-commands|template repo) "\n'
wsp skill show wsp-manage |
    grep -E '^wsp (describe|exec|skill|repo setup-commands|template repo) ' | cut -c1-110
sleep 1
