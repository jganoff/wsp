# Design Tenets

Principles that guide wsp's design. When tenets conflict, higher-ranked tenets within a section win.

## Git & Mirror Management

1. **No leakage into clones.** A workspace clone looks like a normal `git clone`. No wsp-specific remotes, config, or refs inside `.git/`.
2. **Mirror as shared object cache.** All network fetches flow through the bare mirror. One fetch benefits all workspaces.
   A repository on this machine's filesystem is mirrored like a hosted one. No
   network is involved, but every command then has one path, and a source on an
   unmounted disk still bootstraps from its mirror.
   A workspace mounted without usable global mirror infrastructure may fetch an
   existing clone's actual `origin` directly for documented workspace-local
   operations. This fallback never creates a mirror, registers the repository,
   or rewrites the clone remote; a selected mirror network failure is still a
   failure, not a reason to retry through a different transport.
3. **Offline-first bootstrapping.** `wsp new` works without network if the mirror is populated.
4. **Mirrors are invisible infrastructure.** Users never manage mirrors. wsp creates, fetches, and garbage-collects them automatically as a side effect of normal operations.
5. **Clones are the developer's space.** wsp owns the mirror and `.wsp.yaml`. Inside a clone, the developer has full autonomy.
   `wsp registry mv` is the one command that rewrites a clone's `origin`: the
   user asked for it, and only an `origin` that still names the old address changes.
   Workspaces may capture registry names and URLs in `.wsp.yaml` for direct
   additions when global state is unavailable. This snapshot is refreshed only
   by `wsp doctor --fix` on the host. Capturing URLs never creates mirrors or
   registrations.

## Safety

1. **Prevent data loss by default.** Destructive operations use deferred cleanup (like git's reflog + gc pattern) so mistakes are recoverable. Permanent deletion is opt-in, not the default.
2. **Operations are resumable.** Multi-repo operations tolerate partial failure. Re-running a command that crashed halfway produces the same result as if it succeeded the first time. No journals, no recovery commands — just run it again.
3. **Surface hidden state.** If the user's checkout doesn't match what wsp expects (wrong branch, detached HEAD), say so loudly. Silent "clean" status that hides at-risk work is a bug.
4. **Fail closed on ambiguity.** When safety checks can't determine if work is saved (fetch fails, branch detection is ambiguous), block the operation rather than guess.

## Speed

1. **Fast is invisible.** Local operations finish before the user notices. Never show progress for work already done.
2. **Slow is legible.** Say what you are fetching, and how much, before waiting on it. Silence past a second is a bug. Use the shared progress bar: show measured completion when known and motion when unknown, with the current operation named.
3. **Reads stay local.** Status, list, and completion answer from local state. Network work is opt-in.

## Agent Use

1. **Self-discoverable.** An agent dropped into a workspace can discover and operate wsp without human guidance.
2. **Safe to explore.** Read-only commands have no side effects. Destructive operations require explicit opt-in.
3. **Structured output is the contract.** Every command supports `--json`. Agents never scrape terminal output.
   Under `--json`, stdout is exactly one JSON value: a typed object on success,
   `{"error": "..."}` on failure (usage errors included), with exit code 0, 1
   or 2 (usage error, or a paused `sync`). stderr may carry progress text, never
   JSON. The exceptions (`whatsnew`, `completion`, `help`, `setup`, `init`, `template export --stdout`) are
   registered with reasons in `crates/wsp/tests/json_contract/table.rs`, which
   fails when a command has neither a row nor an exemption.
   Every command with a row also answers `--schema` with the JSON Schema of
   that output. The schema is generated from the types that serialize it, and
   the contract test validates every real output against it.

## Human Use

1. **Daily ops are muscle memory.** Common commands are top-level, short, and need no flags for the default case.
2. **No surprises.** Behavior should match what the user expects before reading the docs. Respect explicit user choices — don't override them with automation.
3. **Workspace from context.** Every command that operates on a single workspace must accept the workspace name as an optional positional and fall back to CWD detection when omitted. Users working inside a workspace should never be forced to name it.
4. **Progressive disclosure.** Simple surface, power underneath. Complexity is opt-in.
5. **Explicit side effects.** If a command modifies state, the user chose to run it. No silent mutations hiding inside read commands.
6. **Just workspace management.** wsp is not a build tool, CI system, or git replacement. It orchestrates multi-repo context — nothing more.
7. **Don't duplicate unix.** If something is easy to do by piping `--json` output through `jq`, `grep`, or other standard tools, don't add a flag for it. Compose, don't accumulate.
   `wsp ls --quiet` is a narrow exception: it emits workspace names only for
   direct shell composition. Agents and other programmatic consumers use
   `--json`.
8. **Freeform text without quotes.** Commands that accept freeform text as a positional argument must support `--` to collect and join trailing tokens. Users should not need shell quoting for multi-word input that contains spaces, flags, or UUIDs.
