#!/usr/bin/env bash
# `wsp rm --yes` refuses a workspace whose .wsp.yaml is gone, and --force keeps it recoverable.
# Usage: rm-missing-metadata.sh <wsp-binary>
set -euo pipefail
WSP=$(realpath "$1")
T=/tmp/wspdemo
rm -rf "$T"; mkdir -p "$T/src/app" "$T/home"
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1 GIT_CONFIG_GLOBAL=$T/gitconfig GIT_CONFIG_NOSYSTEM=1
printf '[user]\n\temail = demo@example.com\n\tname = Demo\n[init]\n\tdefaultBranch = main\n' > "$T/gitconfig"
cd "$T/src/app"
git init -q; git commit -q --allow-empty -m one
"$WSP" registry add "$T/src/app" >/dev/null 2>&1
"$WSP" new dev app >/dev/null 2>&1
cd "$HOME/dev/workspaces"

show() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.7; "$@" 2>&1 | fold -s -w 96 || true; sleep 1; }
echo 'unsaved work' > dev/app/notes.txt
show ls dev/app
show rm dev/.wsp.yaml
show "$WSP" rm dev --yes
show "$WSP" rm dev --force
show "$WSP" recover dev
show cat dev/app/notes.txt
