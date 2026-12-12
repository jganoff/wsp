#!/usr/bin/env bash
# A local path or file: URL in the registry gets an explanation, not a parser error.
# Usage: local-path-error.sh <wsp-binary>
WSP=$(realpath "$1")
T=/tmp/wspdemo; rm -rf $T; mkdir -p $T
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1
mkdir -p "$HOME" "$XDG_DATA_HOME/wsp"
show() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.6; "$@" 2>&1 | fold -s -w 78; sleep 0.9; }
show $WSP registry add /srv/git/demo.git
show $WSP registry add file:///srv/git/demo.git
