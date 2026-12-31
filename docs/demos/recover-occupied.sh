#!/usr/bin/env bash
# `wsp recover` when something already sits at the workspace's location: a
# directory with files is left alone, and an empty one is replaced.
# Usage: recover-occupied.sh <wsp-binary>
set -e
WSP=$(realpath "$1")
T=/tmp/wspdemo; rm -rf $T; mkdir -p $T/home
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1
run() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.6; "$@" || true; sleep 0.8; }
$WSP new checkout --empty >/dev/null 2>&1
$WSP rm checkout --yes >/dev/null 2>&1
cd "$HOME/dev/workspaces"
mkdir checkout; echo mine > checkout/notes
run $WSP recover checkout
run cat checkout/notes
run $WSP ls --removed
run mv checkout my-notes
run mkdir checkout
run $WSP recover checkout
run ls -A checkout my-notes
