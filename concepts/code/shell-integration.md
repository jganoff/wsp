---
type: code
title: Shell integration
description: The generated shell wrapper and how it learns where to cd
resource:
  - crates/wsp/src/cli/completion.rs
  - crates/wsp/src/shellcd.rs
  - crates/wsp/src/shellnav.rs
---
- `completion.rs` `run` prints a wrapper function for bash, zsh, fish or
  PowerShell, plus dynamic completion. Each dialect is written out separately.
- The wrapper does not parse argv or interpret output. The binary tells it
  where to go through the `WSP_CD_FILE` scratch file, and learns the caller's
  directory from `WSP_PWD`. `WSP_SHELL` says the wrapper is active.
- `shellnav.rs` marks commands that relocate a directory, so the wrapper steps
  out first and comes back afterwards. `shellcd.rs` writes the destination.
- Behaviour is tested against real shells in `tests/shell_cd.rs`, not by
  string matching on the generated text.
