#!/usr/bin/env bash
# SIGKILL `wsp sync` while it fetches into the clone, then sync again.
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
publish() {
    echo "$1" > work/README
    git -C work add README
    git -C work commit -m "$1" >/dev/null
    git -C work push origin main >/dev/null 2>&1
}
publish one
"$wsp" config set workspaces-dir "$scratch/workspaces" >/dev/null 2>&1
"$wsp" registry add "$scratch/app.git" >/dev/null 2>&1
"$wsp" new dev app >/dev/null 2>&1
publish two

# Hold the fetch into the clone, so that the kill always lands inside it.
mkdir bin
cat > bin/git <<'WRAPPER'
#!/bin/sh
case "$1 $PWD" in
"fetch "*/workspaces/*)
    : > "$DEMO/reached"
    while [ -d "$DEMO" ] && [ ! -e "$DEMO/release" ]; do sleep 0.05; done
    exit 1
    ;;
esac
PATH=$DEMO_PATH exec git "$@"
WRAPPER
chmod +x bin/git

printf '$ wsp sync dev    # killed with SIGKILL while fetching\n'
DEMO="$scratch" DEMO_PATH="$PATH" PATH="$scratch/bin:$PATH" \
    "$wsp" sync dev >/dev/null 2>&1 &
sync=$!
while [ ! -e reached ]; do
    kill -0 "$sync"
    sleep 0.05
done
kill -KILL "$sync"
wait "$sync" 2>/dev/null || true
touch release
sleep 1

run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

cd workspaces/dev
run git -C app status --short --branch
run wsp sync
run wsp repo rm app
