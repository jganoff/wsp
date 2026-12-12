#!/usr/bin/env bash
# Usage errors under --json are JSON on stdout with exit code 2.
# Usage: json-usage-error.sh <wsp-binary>
WSP=$(realpath "$1")
T=/tmp/wspdemo; rm -rf $T; mkdir -p $T
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1
mkdir -p "$HOME" "$XDG_DATA_HOME/wsp"
show() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.6; "$@" 2>/dev/null; echo "exit=$?"; sleep 0.8; }
show $WSP --json no-such-command
show $WSP --json rename
