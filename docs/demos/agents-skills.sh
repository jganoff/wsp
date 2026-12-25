#!/usr/bin/env bash
# Shows the skill files in a new workspace, and the instructions they point at.
# Usage: agents-skills.sh <wsp-binary>
set -e
WSP=$(realpath "$1")
T=/tmp/wspdemo; rm -rf $T; mkdir -p $T
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1
mkdir -p "$HOME" "$XDG_DATA_HOME/wsp"
printf 'branch_prefix: demo\nrepos: {}\n' > "$XDG_DATA_HOME/wsp/config.yaml"
run() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.6; "$@" 2>&1 | head -${LINES_MAX:-20}; sleep 0.8; }
$WSP new checkout-flow --empty >/dev/null 2>&1
cd "$HOME/dev/workspaces/checkout-flow"
run ls .claude/skills .agents/skills
run diff -r .claude/skills .agents/skills
echo "identical"
run cat .agents/skills/wsp-report/SKILL.md
LINES_MAX=8 run "$WSP" skill show wsp-report
