#!/usr/bin/env bash
# `wsp repo rm` with a fetch stage an older wsp left in the clone.
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch" XDG_DATA_HOME="$scratch/data"
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL="$scratch/gitconfig"
cat > "$GIT_CONFIG_GLOBAL" <<'CONFIG'
[user]
	email = demo@test.local
	name = Demo
[commit]
	gpgsign = false
[init]
	defaultBranch = main
CONFIG

cd "$scratch"
git init --bare app.git >/dev/null
git clone app.git work >/dev/null 2>&1
echo app > work/README
git -C work add README
git -C work commit -m init >/dev/null
git -C work push origin main >/dev/null 2>&1
"$wsp" config set workspaces-dir "$scratch/workspaces" >/dev/null 2>&1
"$wsp" registry add "$scratch/app.git" >/dev/null 2>&1
"$wsp" new dev app >/dev/null 2>&1

# What wsp 0.23 left behind when it was interrupted during a fetch.
git init --bare workspaces/dev/app/.wsp-fetch-AbC123 >/dev/null 2>&1

cd workspaces/dev
run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

run git -C app status --short
run wsp repo rm app
