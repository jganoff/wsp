#!/usr/bin/env bash
# `wsp rm` and `wsp repo rm` on a workspace whose only unmerged change is `é.txt`.
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
# Git's default path quoting. Some environments turn it off, which hides the bug.
unset GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT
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
    printf 'travail\n' > 'é.txt'
    git add 'é.txt'
    git commit -m "add é.txt"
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

run git -C app diff --name-only origin/main
run wsp repo rm app
run wsp rm demo
run ls app
