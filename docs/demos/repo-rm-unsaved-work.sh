#!/usr/bin/env bash
# `wsp repo rm` on a clone with a stash, a commit on another branch, and an
# untracked file that `status.showUntrackedFiles=no` hides from `git status`.
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch" XDG_DATA_HOME="$scratch/data" GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL="$scratch/gitconfig"
git config --global user.email demo@test.local
git config --global user.name Demo
git config --global commit.gpgsign false
git config --global init.defaultBranch main
git config --global url."$scratch/src/".insteadOf "git@test.local:acme/"

{
    git init "$scratch/src/app"
    echo one > "$scratch/src/app/app.txt"
    git -C "$scratch/src/app" add app.txt
    git -C "$scratch/src/app" commit -m init
    "$wsp" registry add git@test.local:acme/app
    "$wsp" new demo app
    cd "$scratch/dev/workspaces/demo/app"
    echo two > app.txt
    git stash push -m "half-finished parser"
    git checkout -b spike
    echo spike > spike.txt
    git add spike.txt
    git commit -m "try another approach"
    git checkout demo
    git config status.showUntrackedFiles no
    echo notes > notes.txt
    cd ..
} >/dev/null 2>&1

run() {
    printf '$ %s\n' "$*"
    sleep 1
    local status=0
    if [ "$1" = wsp ]; then
        shift
        "$wsp" "$@" || status=$?
        printf 'exit %s\n' "$status"
    else
        "$@"
    fi
    printf '\n'
    sleep 1
}

run git -C app status --short
run wsp repo rm app
run ls app
run wsp repo rm app --force
run ls
