#!/usr/bin/env bash
# Registering a directory that is not a Git repository says so, and writes nothing.
# Usage: not-a-repo.sh <wsp-binary>
set -euo pipefail
WSP=$(realpath "$1")
T=/tmp/wspdemo
rm -rf "$T"; mkdir -p "$T/src/plain" "$T/home"
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1 GIT_CONFIG_GLOBAL=$T/gitconfig GIT_CONFIG_NOSYSTEM=1
printf '[user]\n\temail = demo@example.com\n\tname = Demo\n' > "$T/gitconfig"
cd "$T/src"

show() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.7; "$@" 2>&1 | fold -s -w 96 || true; sleep 1; }
show "$WSP" registry add ./plain
show find "$T/data" -mindepth 1
