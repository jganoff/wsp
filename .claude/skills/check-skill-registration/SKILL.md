---
name: check-skill-registration
description: Verify all built-in skills are listed in the SKILLS table that drives workspace skill installation and the managed-file checks
user_invocable: true
---

# Check Skill Registration

Built-in skills live in one table, `SKILLS` in `crates/wsp-core/src/agentmd.rs`, and are written, as stubs that point at `wsp skill show <name>`, under every directory in `SKILL_HARNESS_DIRS` (`.claude`, `.agents`). `check_skill_harness_dir()` in `crates/wsp-core/src/workspace.rs` derives its managed sets from that same table, so `wsp rm` and `wsp rename` don't flag them as user content.

## Steps

1. Confirm each bundled `skills/<name>/SKILL.md` has an entry in `SKILLS`.
2. Confirm every harness directory that `install_skill()` writes is listed in `SKILL_HARNESS_DIRS`, and so is covered by the `check_root_content()` dispatch.
3. Run `cargo test -p wsp-core test_check_root_content`.

## When to use

After adding a built-in skill or a harness directory. Adding a skill needs only a `SKILLS` entry. Adding a harness directory needs only a `SKILL_HARNESS_DIRS` entry, and only if its harness documents that convention.
