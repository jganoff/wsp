#!/usr/bin/env bash
# Demo: a hand-written go.work survives `wsp repo add` and `wsp doctor --fix`,
# and both say what the user has to do instead.
#
#   docs/demos/go-work-left-alone.sh target/release/wsp
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch/home" XDG_DATA_HOME="$scratch/data"
export GIT_CONFIG_NOSYSTEM=1
mkdir -p "$HOME"
git config --global user.email demo@test.local
git config --global user.name Demo
git config --global init.defaultBranch main

"$wsp" config set branch-prefix demo >/dev/null 2>&1
"$wsp" config set lang.go true >/dev/null 2>&1
for name in api lib; do
    git init -q "$scratch/$name"
    printf 'module test.local/%s\n\ngo 1.22\n' "$name" > "$scratch/$name/go.mod"
    git -C "$scratch/$name" add go.mod
    git -C "$scratch/$name" commit -qm init
    "$wsp" registry add "$scratch/$name" >/dev/null 2>&1
done
"$wsp" new demo api >/dev/null 2>&1
cd "$HOME/dev/workspaces/demo"
printf 'go 1.22\n\nuse ./api\n\nreplace x/dep => ../mine\n' > go.work

show() {
    printf '\n$ cat go.work\n'
    cat go.work
    sleep 1
}
# Passing checks are dropped so the one that matters fits on the screen.
run() {
    printf '\n$ %s\n' "$*"
    "$@" 2>&1 | grep -vE '✓|^Checking|^$' | sed "s|$scratch|<scratch>|g" | fold -s -w 96 || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

show
run wsp repo add lib
run wsp doctor --fix
show
