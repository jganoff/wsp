---
type: code
title: Workspaces, mirrors and gc
description: How a workspace is created from bare mirrors and removed recoverably
resource:
  - crates/wsp-core/src/workspace.rs
  - crates/wsp-core/src/mirror.rs
  - crates/wsp-core/src/gc.rs
  - crates/wsp-core/src/filelock.rs
---
- `mirror.rs` keeps one bare clone per registered repo. `clone` and `fetch`
  are the only paths to the network for repo content, and every workspace
  benefits from one fetch.
- `workspace.rs`: `create` clones each repo from its mirror into the workspace
  directory and writes `.wsp.yaml` metadata. `add_repos` grows an existing
  workspace. `detect` finds the workspace from a directory, which is how every
  single-workspace command makes its name optional. `load_metadata` reads
  `.wsp.yaml`.
- `remove` does not delete. `gc.rs` `move_to_gc` moves the workspace under the
  gc directory with an entry file, `restore` brings it back (`wsp recover`),
  and `purge` / `maybe_run` delete entries past `retention_days`.
- `filelock.rs` wraps every read-modify-write of config, metadata and templates
  in an advisory lock. Locks are not held across network I/O.
