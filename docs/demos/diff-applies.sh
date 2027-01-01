#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export HOME="$scratch"
export XDG_DATA_HOME="$scratch/data"
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL="$scratch/gitconfig"
cat > "$GIT_CONFIG_GLOBAL" <<'EOF'
[user]
	email = demo@test.local
	name = Demo
[commit]
	gpgsign = false
[init]
	defaultBranch = main
EOF

git init "$scratch/app" >/dev/null
printf 'one\ntwo\n\n\n\n' > "$scratch/app/notes"
git -C "$scratch/app" add notes
git -C "$scratch/app" commit -m init >/dev/null
cd "$scratch"
"$wsp" config set workspaces-dir "$scratch/workspaces" >/dev/null
"$wsp" config set hints false >/dev/null
"$wsp" registry add ./app >/dev/null 2>&1
"$wsp" new demo app >/dev/null 2>&1
cd "$scratch/workspaces/demo/app"
printf 'one\nTWO\n\n\n\n' > notes

run() {
    printf '\n$ %s\n' "$*"
    "$@" || true
    sleep 1
}
wsp() { "$wsp" "$@"; }

printf '$ wsp diff --json | jq -r ".repos[0].diff" > change.patch\n'
wsp diff --json | jq -r '.repos[0].diff' > "$scratch/change.patch"
sleep 1
run cat -A "$scratch/change.patch"
run git checkout -q notes
run git apply "$scratch/change.patch"
run git status --short
