#!/usr/bin/env bash
# A repository transferred to another owner is followed by one command.
# Usage: registry-mv.sh <wsp-binary>
set -euo pipefail
WSP=$(realpath "$1")
T=/tmp/wspdemo
rm -rf "$T"; mkdir -p "$T/home" "$T/hub/acme" "$T/hub/acme-labs"
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1 GIT_CONFIG_GLOBAL=$T/gitconfig GIT_CONFIG_NOSYSTEM=1
printf '[user]\n\temail = demo@example.com\n\tname = Demo\n[commit]\n\tgpgsign = false\n[url "%s/hub/"]\n\tinsteadOf = git@github.com:\n' "$T" > "$T/gitconfig"
git init -q -b main "$T/work"
git -C "$T/work" commit -q --allow-empty -m one
git clone -q --bare "$T/work" "$T/hub/acme/tools.git"
git init -q --bare "$T/hub/acme-labs/empty.git"
{
    "$WSP" config set workspaces-dir "$T/ws"
    "$WSP" config set hints false
    "$WSP" registry add git@github.com:acme/tools.git
    "$WSP" template new packaging tools
    "$WSP" new fix-build tools
} >/dev/null 2>&1
# The transfer itself happens on the host.
mv "$T/hub/acme/tools.git" "$T/hub/acme-labs/tools.git"
cd "$T"

show() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.7; "$@" 2>&1 | fold -s -w 96 || true; sleep 1.2; }
show "$WSP" registry ls
show "$WSP" registry mv tools acme-labs/empty
show "$WSP" registry mv tools acme-labs/tools
show "$WSP" registry ls
show git -C ws/fix-build/tools config remote.origin.url
show "$WSP" sync fix-build
