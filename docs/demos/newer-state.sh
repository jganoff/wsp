#!/usr/bin/env bash
# A workspace and config written by a newer wsp: unknown fields survive an edit,
# and a newer schema version is refused instead of rewritten.
# Usage: newer-state.sh <wsp-binary>
set -e
WSP=$(realpath "$1")
T=/tmp/wspdemo; rm -rf $T; mkdir -p $T
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1
mkdir -p "$HOME" "$XDG_DATA_HOME/wsp"
printf 'branch_prefix: demo\nfuture_setting: keep-me\nrepos: {}\n' > "$XDG_DATA_HOME/wsp/config.yaml"
run() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.6; "$@" || true; sleep 0.8; }
$WSP new checkout --empty >/dev/null 2>&1
cd "$HOME/dev/workspaces/checkout"
run $WSP config set branch-prefix team
run grep future_setting "$XDG_DATA_HOME/wsp/config.yaml"
sed -i 's/^version: .*/version: 99/' .wsp.yaml; grep -q '^version: 99' .wsp.yaml || echo 'version: 99' >> .wsp.yaml
cd "$T"
run $WSP describe checkout -- new description
run grep -c 'version: 99' "$HOME/dev/workspaces/checkout/.wsp.yaml"
