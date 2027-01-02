#!/usr/bin/env bash
# Shows doctor finding skill files an older wsp left behind, and --fix
# rewriting them as stubs.
# Usage: doctor-skills.sh <wsp-binary>
set -e
WSP=$(realpath "$1")
T=/tmp/wspdemo; rm -rf $T; mkdir -p $T
export HOME=$T/home XDG_DATA_HOME=$T/data NO_COLOR=1
mkdir -p "$HOME" "$XDG_DATA_HOME/wsp"
printf 'branch_prefix: demo\nrepos: {}\n' > "$XDG_DATA_HOME/wsp/config.yaml"
run() { printf '$ %s\n' "${*/$WSP/wsp}"; sleep 0.6; "$@" 2>&1 | head -${LINES_MAX:-20} || true; sleep 0.8; }
$WSP new checkout-flow --empty >/dev/null 2>&1
cd "$HOME/dev/workspaces/checkout-flow"
# What a workspace made before skills became stubs holds: full text under
# .claude, nothing under .agents.
for s in wsp-manage wsp-report wsp-new-feature; do
    $WSP skill show $s > .claude/skills/$s/SKILL.md
done
rm -r .agents
run wc -l .claude/skills/wsp-report/SKILL.md
LINES_MAX=40 run "$WSP" doctor
run "$WSP" doctor --fix
LINES_MAX=40 run "$WSP" doctor
run cat .agents/skills/wsp-report/SKILL.md
