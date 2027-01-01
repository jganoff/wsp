#!/usr/bin/env bash
set -euo pipefail

wsp=$(realpath "${1:-target/release/wsp}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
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

git init --bare "$scratch/acme/app.git" >/dev/null
git clone "$scratch/acme/app.git" "$scratch/work" >/dev/null 2>&1
(
    cd "$scratch/work"
    git commit --allow-empty -m init >/dev/null
    git push origin main >/dev/null 2>&1
)

# Stands in for an SSH client that asks for browser approval and leaves the
# line open while it waits.
cat > "$scratch/ssh" <<EOF
#!/bin/sh
printf '请在浏览器中确认登录：https://sso.test.local/device' >&2
sleep 1
echo >&2
cd "$scratch"
for last; do :; done
exec sh -c "\$last"
EOF
chmod +x "$scratch/ssh"
export GIT_SSH_COMMAND="$scratch/ssh" GIT_SSH_VARIANT=ssh

cd "$scratch"
printf '$ wsp registry add git@test.local:acme/app.git\n'
"$wsp" registry add git@test.local:acme/app.git
sleep 1
printf '\n$ wsp repo fetch --all\n'
"$wsp" repo fetch --all
sleep 1
