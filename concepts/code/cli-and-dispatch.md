---
type: code
title: CLI tree and dispatch
description: Where commands are defined, how they are dispatched, and how output is rendered
resource:
  - crates/wsp/src/cli/mod.rs
  - crates/wsp/src/main.rs
  - crates/wsp/src/output.rs
  - crates/wsp/src/context.rs
---
- `cli/mod.rs` `build_cli` assembles the clap tree from one `cmd()` per module
  under `cli/`. `dispatch` matches primary command names and calls each
  module's `run`, which returns an `Output` value and prints nothing itself.
- `main.rs` handles parse errors (JSON under `--json`, clap's exit code),
  answers `help`, `completion` and `--schema` early, then builds the
  `InvocationContext` (`context.rs`): host state, or workspace-local mode when
  the global data directory cannot be used.
- `output.rs` `render` turns an `Output` into tables or text, or into JSON.
- The unit tests in `cli/mod.rs` check the clap tree against the `--json`
  contract table and the `--schema` table (see [[json-contract]]).
