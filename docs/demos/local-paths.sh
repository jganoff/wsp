#!/usr/bin/env bash
# A repository on this machine registers by its path, whatever way it is spelled.
# Usage: local-paths.sh <wsp-binary>
set -euo pipefail
WSP=$(realpath "$1")
T=/tmp/wspdemo
rm -rf "$T"; mkdir -p "$T/src" "$T/home"
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1 GIT_CONFIG_GLOBAL=$T/gitconfig GIT_CONFIG_NOSYSTEM=1
printf '[user]\n\temail = demo@example.com\n\tname = Demo\n[commit]\n\tgpgsign = false\n' > "$T/gitconfig"
git init -q -b main "$T/src/work"
git -C "$T/src/work" commit -q --allow-empty -m one
git clone -q --bare "$T/src/work" "$T/src/demo.git"
git -C "$T/src/work" remote add origin ../demo.git
"$WSP" config set workspaces-dir "$T/ws" >/dev/null
"$WSP" config set branch-prefix demo >/dev/null
"$WSP" config set hints false >/dev/null
cd "$T/src"

show() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.7; "$@" 2>&1 | fold -s -w 96 || true; sleep 1; }
show "$WSP" registry add ./demo.git
show "$WSP" registry add file:///tmp/wspdemo/src/demo.git
show "$WSP" registry ls
show "$WSP" new demo-ws demo
show git -C "$T/ws/demo-ws/demo" remote -v
git -C "$T/src/work" commit -q --allow-empty -m two
git -C "$T/src/work" push -q origin main
show "$WSP" sync demo-ws
mv "$T/src/demo.git" "$T/src/moved.git"
printf '$ wsp doctor\n'; sleep 0.7
{ "$WSP" doctor 2>&1 || true; } | grep -A1 'path missing' | fold -s -w 96; sleep 1.5
