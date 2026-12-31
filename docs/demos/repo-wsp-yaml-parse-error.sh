#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch"
export XDG_DATA_HOME="$scratch/data"
clone="$scratch/workspaces/demo/app"
mkdir -p "$XDG_DATA_HOME/wsp" "$clone"
cat > "$XDG_DATA_HOME/wsp/config.yaml" <<'YAML'
repos:
  test.local/acme/app:
    url: git@test.local:acme/app.git
    added: 2024-01-01T00:00:00Z
YAML
cat > "$scratch/workspaces/demo/.wsp.yaml" <<'YAML'
name: demo
branch: demo
created: 2024-01-01T00:00:00Z
repos:
  test.local/acme/app:
YAML
cd "$clone"
printf 'repos: {x: 1}\nsetup_commands: [keepme]\n' > .wsp.yaml

run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

run cat .wsp.yaml
run wsp repo setup-commands add --repo -- new
run wsp repo setup-commands ls
run cat .wsp.yaml
