#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -r -- "$scratch"' EXIT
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

git init --bare "$scratch/app.git" >/dev/null
git clone "$scratch/app.git" "$scratch/work" >/dev/null 2>&1
(
    cd "$scratch/work"
    echo app > README
    git add README
    git commit -m init >/dev/null
    git push origin main >/dev/null 2>&1
)

cd "$scratch"
"$wsp" registry add "$scratch/app.git" >/dev/null
"$wsp" template new app "$scratch/app.git" >/dev/null

run() {
    printf '\n$ wsp %s\n' "$*"
    "$wsp" "$@" || true
    sleep 1
}

run template config set app sync-strategy merge
run template config set app sync-strategyX rebase
