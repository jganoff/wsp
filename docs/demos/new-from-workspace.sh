#!/usr/bin/env bash
# Deterministic scenario for PR #244. Usage: demo232.sh <wsp-binary>
set -e
WSP=$(realpath "$1")
T=/tmp/wspdemo; rm -rf $T; mkdir -p $T
export HOME=$T/home XDG_DATA_HOME=$T/data GIT_CONFIG_GLOBAL=$T/gitconfig NO_COLOR=1
mkdir -p "$HOME" "$T/remotes/acme/widgets.git" "$T/src"
git config --global user.email d@example.com; git config --global user.name demo; git config --global commit.gpgsign false
git init -q --bare -b main "$T/remotes/acme/widgets.git"
git -C "$T/src" init -q -b main && echo hi > "$T/src/README.md" && git -C "$T/src" add . && git -C "$T/src" commit -qm init
git -C "$T/src" push -q "$T/remotes/acme/widgets.git" main
git daemon --reuseaddr --export-all --base-path="$T/remotes" --listen=127.0.0.1 --port=19418 "$T/remotes" >/dev/null 2>&1 &
D=$!; trap 'kill $D 2>/dev/null' EXIT; sleep 1
mkdir -p "$XDG_DATA_HOME/wsp"; printf "branch_prefix: demo\nrepos: {}\n" > "$XDG_DATA_HOME/wsp/config.yaml"
run() { printf "\$ %s\n" "${*/$WSP/wsp}"; sleep 0.6; "$@"; sleep 0.8; }
$WSP new refund-flow --empty >/dev/null 2>&1
cd "$HOME/dev/workspaces/refund-flow"
$WSP repo add git://127.0.0.1:19418/acme/widgets.git >/dev/null 2>&1
printf '# inside the refund-flow workspace\n'
run $WSP new fix-retry
run head -1 ../fix-retry/AGENTS.md
