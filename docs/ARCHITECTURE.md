# Architecture

## Overview

wsp is a Cargo workspace split into two crates:

**`crates/wsp-core/`** — pure library crate. No clap, no owo-colors, no ctrlc. Usable as a library by tools that embed wsp logic.

| Module | Purpose |
|--------|---------|
| `src/config.rs` | Config loading/saving, XDG paths, dangerous git key denylist |
| `src/git.rs` | Git command execution wrapper |
| `src/giturl.rs` | URL parsing and shortname resolution. `parse` is pure: no filesystem access |
| `src/local_path.rs` | Local repositories: the `local/<hash>/<name>` identity (lexical) and `resolve`, which turns what a user typed (relative, `~`, `file:`, symlink) into the absolute path that is stored |
| `src/mirror.rs` | Bare clone management |
| `src/workspace.rs` | Workspace CRUD and clone ops |
| `src/workspace_add.rs` | Workspace-local add: membership check, staged clone, exclusive publication, adoption of an existing clone, clone validation |
| `src/gc.rs` | Deferred deletion and recovery (gc pattern) |
| `src/output.rs` | All serializable output structs (used by both library users and the binary). Each derives `JsonSchema`, and every struct and field needs a doc comment: it becomes the field's description in `--schema` |
| `src/template.rs` | Template management |
| `src/discovery.rs` | Template discovery |
| `src/lang/` | Language integration hooks (Go workspace, etc.) |
| `src/agentmd.rs` | AGENTS.md/CLAUDE.md generation and skill installation |
| `src/filelock.rs` | Advisory flock-based locking via fs2 |

**`crates/wsp/`** — thin binary crate. CLI definitions, table rendering, ANSI output.

| Module | Purpose |
|--------|---------|
| `src/main.rs` | Entry point with signal handling |
| `src/cli/` | Clap command definitions and dispatch |
| `src/cli/schema.rs` | `--schema`: which output types each `--json` command prints, and the JSON Schema built from them |
| `src/context.rs` | `InvocationContext`: detects the enclosing workspace first, then classifies global state and capabilities |
| `src/transport.rs` | `refresh_clone`: per-clone fetch through an existing mirror or directly from the clone's `origin` |
| `src/output.rs` | Table formatting, ANSI rendering, `print_gc_warning` |

## Dependency Rule

**`crates/xtask/`** — repo automation, never shipped. Tasks run against the
repository rather than a workspace: drafting release notes today, more later.
Reached through `just` recipes. Kept out of `crates/wsp` so the product stays a
workspace manager.

`crates/wsp-core` must not depend on `clap`, `owo-colors`, or `ctrlc`. Keep it embeddable. All CLI concerns belong in `crates/wsp`.

## Authority Split: Workspace-Local vs Host

Each invocation resolves who owns what before running (`context.rs`):

| Authority | Owns |
|-----------|------|
| Mounted workspace (`.wsp.yaml`) | Membership, directory mapping, branch intent, settings, and the captured registry names and URLs |
| Each clone | Its actual `origin`, refs and checkout |
| Global state (config, mirrors, templates, approvals) | Registered URLs, shared mirrors and machine defaults |

The enclosing workspace is detected from the invocation directory before
global paths are read, and the detected root wins over any configured
`workspaces_dir`. Global state is classified as `Availability` (absent,
unavailable, read-only, available, malformed, unknown) by `GlobalCapabilities`
in `wsp-core/src/config.rs`, per store, without creating anything. The mode
follows the registry alone: an invocation inside a workspace runs in
`workspace_local` mode when `config.yaml` is absent or the registry (the
config file and its data directory) is not writable, and in `host` mode
otherwise. The other stores do not change the mode; a host invocation whose
mirror store is unavailable still runs in `host` mode and refreshes through
`origin`. Malformed or unsupported global configuration fails the invocation
instead of being treated as empty, except under `wsp doctor`, which reports
it.

In `workspace_local` mode the supported commands (see
[usage](usage.md) and `skills/wsp-manage/SKILL.md`) read and write only the
mounted workspace. Commands that need host authority call
`require_host_paths()` and fail before changing anything. Local mode never
registers a repository, creates a mirror, imports templates, runs setup or
writes hint and version state.

Network refreshes go through `transport.rs`. A mirror is used only when this
invocation may write it and a matching one exists; otherwise the clone's own
`origin` is fetched directly and the reason is reported. A failed refresh
through the selected transport is a failure, never a cue to retry through the
other one. Origin identity must match the workspace metadata. See
`docs/design-tenets.md` (tenets 2 and 5, Git & Mirror Management).

`repo add <url>` clones into a private `.wsp-add-*` directory inside the
workspace, then publishes it with a no-replace rename and records membership
under the metadata lock. Interrupted staging directories are reported by
`wsp doctor` and never removed automatically. A member added this way stays
valid when the host later has a registry: nothing registers it, rewrites its
`origin` or moves its directory.

## Context Repos (Removed)

Context repos (pinned to a specific ref via `@ref` syntax) were removed. All repos in a workspace are active and get the workspace branch. The `@ref` syntax is silently stripped by `parse_repo_ref`. `WorkspaceRepoRef` and `BTreeMap<String, Option<WorkspaceRepoRef>>` are kept for backward-compatible deserialization of old `.wsp.yaml` files — the `ref` field is ignored at runtime.
