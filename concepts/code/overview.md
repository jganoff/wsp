---
type: code
title: wsp overview
description: What wsp is and how its three crates fit together
resource:
  - crates/wsp-core/src/lib.rs
  - crates/wsp/src/main.rs
  - crates/xtask/src/main.rs
---
wsp is a multi-repo workspace manager. A workspace is a directory of ordinary
git clones that share one branch name. Each clone comes from a bare mirror
that wsp owns, so creating a workspace is fast and works offline.

Three crates:

- `crates/wsp-core`: the embeddable library. It handles config, the repo
  registry, mirrors, workspace create/remove, gc, templates and the output
  structs. It never depends on clap.
- `crates/wsp`: the binary. It holds the clap tree, dispatch, rendering,
  progress, the shell wrapper and `--json` / `--schema`. `main` parses the
  arguments, answers `help`, `completion` and `--schema` before resolving any
  state, then dispatches.
- `crates/xtask`: repo automation (release notes, checks) run through `just`.

The parts are described in [[workspaces-and-mirrors]], [[cli-and-dispatch]],
[[json-contract]], [[shell-integration]] and [[templates]].
