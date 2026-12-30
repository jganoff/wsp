#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch"
export XDG_DATA_HOME="$scratch/data"
cd "$scratch"
mkdir -p "$XDG_DATA_HOME/wsp"
config="$XDG_DATA_HOME/wsp/config.yaml"

run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

printf '# config.yaml written by a newer wsp\n'
echo 'version: 99' > "$config"
run wsp ls
run wsp ls --json
printf '\n# config.yaml with a YAML mistake\n'
echo 'repos: [' > "$config"
run wsp ls
