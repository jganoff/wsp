#!/usr/bin/env bash
# `wsp <command> --schema` prints the JSON Schema of that command's --json
# output, needing no arguments and no readable config.
# Usage: schema.sh <wsp-binary>
WSP=$(realpath "$1")
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1
mkdir -p "$HOME" "$XDG_DATA_HOME/wsp"
printf 'not: [valid yaml\n' > "$XDG_DATA_HOME/wsp/config.yaml"
cd "$T" || exit 1
wsp() { "$WSP" "$@"; }
show() { printf '$ %s\n' "$*"; sleep 0.6; eval "$*"; echo "exit=$?"; sleep 1.2; }
show "wsp template show tpl --json"
show "wsp template show --schema | jq '{title, oneOf}'"
show "wsp st --schema | jq '.\"\$defs\".RepoStatusEntry.properties.ahead'"
show "wsp sync --schema | jq '.\"\$defs\".SyncRepoStatus.oneOf[].const'"
show "wsp whatsnew --schema"
