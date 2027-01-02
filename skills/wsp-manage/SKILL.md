---
name: wsp-manage
description: Manage multi-repo workspaces with wsp
user_invocable: true
---

# wsp — Multi-Repo Workspace Manager

Use `wsp` to manage workspaces that span multiple git repositories. Each workspace creates local clones from bare mirror clones, sharing a single branch name across repos.

**Always use `--json` when calling wsp programmatically.** JSON output goes to stdout; progress messages go to stderr.

With `--json`, stdout holds exactly one JSON value. A success is an object whose shape `wsp <command> --schema` describes. A failure is `{"error": "<message>"}`, and that includes usage errors such as an unknown subcommand or a missing argument. Exit code 0 is success, 1 is a failure (a per-repo failure inside an otherwise normal result, such as a failed `exec` or `fetch`, also exits 1 and keeps the normal shape), and 2 is a usage error or, for `sync`, a paused rebase. stderr may carry progress and hints as text, never JSON. `wsp whatsnew`, `wsp completion`, `wsp help`, `wsp setup` and `wsp init` do not answer in JSON, and `template export --stdout` prints the raw template.

## Quick Reference

### Registry (global repo registry)

```bash
wsp registry add [<url>] [--from <from>] [--pattern <pattern>] [--all] [--ssh] [--https] [--no-discover] # Register and bare-clone a repository
wsp registry ls                                 # List registered repositories [read-only] (alias: list)
wsp registry mv <repo> <destination> [-f]       # Follow a repository that moved to a new address (alias: move)
wsp registry rm <name>                          # Remove a repository and its mirror (alias: remove)
```

### Templates (shareable workspace definitions)

```bash
wsp template new <name> [<repos>]... [-w <from-workspace>] [-f <file>] [-d <description>] # Create a new template
wsp template import <file> [--name <name>] [--update] [--force] # Import a template from a .wsp.yaml file
wsp template ls                                 # List all templates [read-only] (alias: list)
wsp template show <name>                        # Show template contents [read-only]
wsp template rm <name>                          # Remove a template (alias: remove)
wsp template rename <old> <new> [--force]       # Rename a template
wsp template export <name> [--stdout]           # Export a template to a file or stdout [read-only]
wsp template repo add <name> <repos>...         # Add repos to a template
wsp template repo rm <name> <repos>...          # Remove repos from a template (alias: remove)
wsp template config set <name> <key> <value>    # Set a template config override
wsp template config get <name> <key>            # Get a template config value [read-only]
wsp template config unset <name> <key>          # Unset a template config override
wsp template agent-md set <name> <path>         # Set AGENTS.md content from a file (use - for stdin)
wsp template agent-md unset <name>              # Clear AGENTS.md content from a template
wsp template setup-commands ls <name> <repo>    # List setup commands for a repo in a template [read-only] (alias: list)
wsp template setup-commands add <name> <repo> -- <cmd>... # Add a setup command for a repo in a template
wsp template setup-commands rm <name> <repo> -- <cmd>... # Remove a setup command for a repo in a template (alias: remove)
wsp template setup-commands clear <name> <repo> # Clear all setup commands for a repo in a template
```

### Workspaces

```bash
wsp new [<workspace>] [-b <branch>] [<repos>]... [-t <template>] [-w <from-workspace>] [-f <file>] [--empty] [--no-fetch] [-d <description>] [--no-discover] # Create a new workspace (alias: create)
wsp ls [--removed] [-s] [-q] [-t] [-U] [-r]     # List workspaces [read-only] (alias: list)
wsp st [<workspace>] [-v]                       # Git status across workspace repos [read-only] (alias: status)
wsp diff [<workspace>] [-- <args>...]           # Show git diff across workspace repos [read-only]
wsp log [<workspace>] [--oneline] [-- <args>...] # Show commits ahead of upstream per workspace repo [read-only]
wsp sync [<workspace>] [--strategy <strategy>] [--dry-run] [--abort] [-y] # Fetch and rebase/merge all workspace repos
wsp exec [<workspace>] -- <command>...          # Run a command in each repo of a workspace
wsp cd <workspace>                              # Change directory into a workspace
wsp rm [<workspace>]... [-f] [-y]               # Remove one or more workspaces (alias: remove)
wsp recover <workspace>                         # Restore a recently removed workspace
wsp rename [old] <new>                          # Rename a workspace, its directory, and git branches
wsp describe [<workspace>] [-- <text>...]       # Set or update a workspace description
wsp repo add [<repos>]... [-t <template>] [--no-discover] [--no-fetch] # Add repos to current workspace
wsp repo rm <repos>... [-f]                     # Remove repo(s) from the current workspace (alias: remove)
wsp repo fetch [--all] [--prune]                # Fetch updates for workspace repos
wsp repo ls                                     # List repos in the current workspace [read-only] (alias: list)
wsp repo setup [<repos>]... [--all]             # Run setup commands for repos in the current workspace
wsp repo setup-commands ls [<repo>]             # List merged setup commands with provenance [read-only] (alias: list)
wsp repo setup-commands add [<repo>] [--registry] [--workspace] [--repo] -- <cmd>... # Add a setup command for a repo
wsp repo setup-commands rm [<repo>] [--registry] [--workspace] [--repo] -- <cmd>... # Remove a setup command for a repo (alias: remove)
wsp repo setup-commands clear [<repo>] [--registry] [--workspace] [--repo] [-y] # Clear all setup commands for a repo at a scope
```

### Config

```bash
wsp config ls [--global]                        # List all config values [read-only] (alias: list)
wsp config get <key> [--global]                 # Get a config value [read-only]
wsp config set <key> <value> [--global]         # Set a config value
wsp config unset <key> [--global]               # Unset a config value
```

### Diagnostics

```bash
wsp doctor [--check-access] [--fix]             # Check workspace and global state for problems
```

### Bundled skills

```bash
wsp skill show <name>                           # Print a bundled skill's instructions [read-only]
```

## JSON Output

**For field types, optionality, enum values and what each field means, ask the binary:**

```bash
wsp st --schema              # JSON Schema of `wsp st --json`
wsp template show --schema   # no arguments needed; nothing runs
```

`wsp <command> --schema` prints a JSON Schema (2020-12) generated from the types that produce the output, so it always matches the `wsp` you are running, and every field has a description. Its top level is a `oneOf`: the command's success shape, or `{"error": "..."}`. It reads no config and needs no workspace, so it works anywhere. Every command with JSON output accepts it.

The examples below show one typical output per command. When an example and `--schema` disagree, `--schema` is right.

### `wsp registry ls --json`
<!-- type: RepoListOutput -->
```json
{
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "url": "git@github.com:acme/api-gateway.git"
    }
  ]
}
```

### `wsp ls --json`
<!-- type: WorkspaceListOutput -->
```json
{
  "hint": "1 removed workspace recoverable (wsp ls --removed)",
  "state": "active",
  "workspaces": [
    {
      "name": "my-feature",
      "branch": "my-feature",
      "repo_count": 2,
      "repos": [
        "github.com/acme/api-gateway",
        "github.com/acme/user-service"
      ],
      "path": "/home/user/dev/workspaces/my-feature",
      "description": "migrating billing to stripe v3",
      "created": "2026-03-01T10:00:00+00:00",
      "last_used": "2026-03-06T15:30:00+00:00",
      "created_from": "backend"
    }
  ]
}
```

### `wsp ls --removed --size --json`
<!-- type: WorkspaceListOutput -->
```json
{
  "state": "removed",
  "workspaces": [
    {
      "name": "old-feature",
      "branch": "old-feature",
      "repo_count": 1,
      "repos": [
        "github.com/acme/api-gateway"
      ],
      "path": "/home/user/.local/share/wsp/gc/old-feature__20260301T100000.000",
      "removed_at": "2026-03-01T10:00:00+00:00",
      "expires_at": "2026-03-08T10:00:00+00:00",
      "size_bytes": 41943040
    }
  ]
}
```

### `wsp st --json`
<!-- type: StatusOutput -->
```json
{
  "workspace": "my-feature",
  "branch": "my-feature",
  "workspace_dir": "/home/user/dev/workspaces/my-feature",
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "description": "migrating billing to stripe v3",
  "created": "2026-01-15T10:00:00Z",
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "path": "/home/user/dev/workspaces/my-feature/api-gateway",
      "branch": "my-feature",
      "ahead": 2,
      "behind": 0,
      "changed": 1,
      "has_upstream": true,
      "role": "active",
      "files": [
        "M src/billing.rs",
        "?? src/stripe/"
      ],
      "expected_branch": "my-feature",
      "pr": {
        "number": 412,
        "url": "https://github.com/acme/api-gateway/pull/412",
        "state": "open",
        "title": "Migrate billing to stripe v3",
        "is_draft": true
      }
    }
  ],
  "root": [
    "AGENTS.md"
  ]
}
```

### `wsp diff --json`
<!-- type: DiffOutput -->
```json
{
  "workspace": "my-feature",
  "branch": "my-feature",
  "workspace_dir": "/home/user/dev/workspaces/my-feature",
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "path": "/home/user/dev/workspaces/my-feature/api-gateway",
      "diff": "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,4 @@\n+use std::io;\n ..."
    }
  ]
}
```

### `wsp log --json`
<!-- type: LogOutput -->
```json
{
  "workspace": "my-feature",
  "branch": "my-feature",
  "workspace_dir": "/home/user/dev/workspaces/my-feature",
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "path": "/home/user/dev/workspaces/my-feature/api-gateway",
      "commits": [
        {
          "hash": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2",
          "authored_at": "2023-11-14T22:13:20+00:00",
          "subject": "feat: add billing endpoint"
        }
      ],
      "raw": "a1b2c3d feat: add billing endpoint\n"
    }
  ]
}
```

### `wsp sync --json`
<!-- type: SyncOutput -->
```json
{
  "workspace": "my-feature",
  "branch": "my-feature",
  "dry_run": false,
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "path": "/home/user/dev/workspaces/my-feature/api-gateway",
      "action": "rebase onto origin/main",
      "status": "ok",
      "ok": true,
      "detail": "2 commit(s) rebased",
      "transport": "direct",
      "fallback_reason": "global data directory is inaccessible"
    }
  ]
}
```

### `wsp sync --abort --json`
<!-- type: SyncAbortOutput -->
```json
{
  "workspace": "my-feature",
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "path": "/home/user/dev/workspaces/my-feature/api-gateway",
      "action": "skip",
      "ok": true
    },
    {
      "identity": "github.com/acme/user-service",
      "shortname": "user-service",
      "path": "/home/user/dev/workspaces/my-feature/user-service",
      "action": "rebase aborted",
      "ok": true
    }
  ]
}
```

### `wsp repo ls --json`
<!-- type: WorkspaceRepoListOutput -->
```json
{
  "workspace": "my-feature",
  "branch": "my-feature",
  "workspace_dir": "/home/user/dev/workspaces/my-feature",
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "dir_name": "api-gateway"
    },
    {
      "identity": "github.com/acme/shared-lib",
      "shortname": "shared-lib",
      "dir_name": "shared-lib"
    }
  ]
}
```

### `wsp exec <workspace> --json -- <command>`
<!-- type: ExecOutput -->
```json
{
  "workspace": "my-feature",
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "path": "/home/user/dev/workspaces/my-feature/api-gateway",
      "directory": "api-gateway",
      "exit_code": 0,
      "ok": true,
      "stdout": "hello\n",
      "stderr": ""
    },
    {
      "identity": "github.com/acme/user-service",
      "shortname": "user-service",
      "path": "/home/user/dev/workspaces/my-feature/user-service",
      "directory": "user-service",
      "exit_code": -1,
      "signal": 15,
      "ok": false,
      "stdout": ""
    }
  ]
}
```

### `wsp repo fetch --json`
<!-- type: FetchOutput -->
```json
{
  "workspace": "my-feature",
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "repos": [
    {
      "identity": "github.com/acme/api-gateway",
      "shortname": "api-gateway",
      "ok": true,
      "transport": "direct",
      "fallback_reason": "mirror_store_unavailable"
    }
  ]
}
```

### `wsp template ls --json`
<!-- type: TemplateListOutput -->
```json
{
  "templates": [
    {
      "name": "backend",
      "repo_count": 3
    }
  ]
}
```

### `wsp template show <name> --json`
<!-- type: TemplateShowOutput -->
```json
{
  "name": "backend",
  "repos": [
    {
      "url": "git@github.com:acme/api-gateway.git",
      "identity": "github.com/acme/api-gateway"
    },
    {
      "url": "git@github.com:acme/user-service.git",
      "identity": "github.com/acme/user-service"
    }
  ]
}
```

### `wsp config ls --json`
<!-- type: ConfigListOutput -->
```json
{
  "settings": [
    {
      "key": "branch-prefix",
      "value": "jg"
    },
    {
      "key": "workspaces-dir",
      "value": "~/dev/workspaces"
    },
    {
      "key": "sync-strategy",
      "value": "rebase",
      "source": "workspace",
      "experimental": true
    }
  ]
}
```

### `wsp config get <key> --json`
<!-- type: ConfigGetOutput -->
```json
{
  "key": "branch-prefix",
  "value": "jg"
}
```

### `Other mutation commands (new, recover, rename, repo add, config set, etc.)`
<!-- type: MutationOutput -->
```json
{
  "ok": false,
  "message": "Repo add partially completed; inspect per-repository outcomes and retry.",
  "duration_ms": 1284,
  "hint": "run `wsp cd my-feature` to enter it",
  "workspace": "my-feature",
  "path": "/home/user/dev/workspaces/my-feature",
  "branch": "my-feature",
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "repos": [
    {
      "identity": "github.com/acme/api",
      "path": "/home/user/dev/workspaces/my-feature/api",
      "clone": "created",
      "membership": "updated",
      "guidance": "failed",
      "setup": "skipped",
      "setup_reason": "workspace_local_policy",
      "template_import": "skipped",
      "transport": "direct",
      "error": "example: generated guidance could not be written"
    }
  ]
}
```

### `wsp rm <workspace>... --json`
<!-- type: WorkspaceRemoveOutput -->
```json
{
  "removals": [
    {
      "workspace": "my-feature",
      "ok": true,
      "message": "Workspace \"my-feature\" removed.",
      "hint": "recoverable until 2026-01-08 — `wsp recover my-feature` restores it, `wsp ls --removed` lists all"
    },
    {
      "workspace": "cleanup",
      "ok": false,
      "error": "workspace \"cleanup\" has unsaved work"
    }
  ]
}
```

### `wsp registry add --from <org> --all --json`
<!-- type: ImportOutput -->
```json
{
  "registered": [
    "github.com/acme/api-gateway",
    "github.com/acme/user-service"
  ],
  "skipped": [
    "github.com/acme/shared-lib"
  ],
  "failed": [
    {
      "name": "github.com/acme/archived",
      "error": "repository is archived"
    }
  ]
}
```

### `wsp registry mv <repo> <destination> --json`
<!-- type: RegistryMoveOutput -->
```json
{
  "from": "github.com/acme/api-gateway",
  "to": "github.com/acme-labs/api-gateway",
  "url": "git@github.com:acme-labs/api-gateway.git",
  "workspaces": [
    "add-billing"
  ],
  "templates": [
    "backend"
  ],
  "failed": [
    {
      "kind": "workspace",
      "name": "old-spike",
      "error": "remote has no configured URL"
    }
  ]
}
```

### `wsp repo setup-commands ls --json`
<!-- type: SetupCommandsOutput -->
```json
{
  "repo": "github.com/acme/api-gateway",
  "commands": [
    {
      "command": "npm install",
      "source": "repo"
    }
  ]
}
```

### `wsp help --json`
<!-- type: HelpTopicListOutput -->
```json
{
  "topics": [
    {
      "name": "gc",
      "summary": "Garbage collection and workspace recovery"
    }
  ]
}
```

### `wsp help <topic> --json`
<!-- type: HelpTopicOutput -->
```json
{
  "name": "gc",
  "summary": "Garbage collection and workspace recovery",
  "text": "gc - garbage collection and workspace recovery\n\n..."
}
```

### `wsp skill show <name> --json`
<!-- type: SkillOutput -->
```json
{
  "name": "wsp-report",
  "description": "Report a wsp issue on GitHub with full diagnostic context",
  "content": "# Report a wsp Issue\n\n..."
}
```

### `wsp doctor --json`
<!-- type: DoctorOutput -->
```json
{
  "ok": false,
  "context": {
    "workspace": "/home/user/dev/workspaces/my-feature",
    "mode": "workspace_local",
    "global_state": "unavailable",
    "global_reason": "global data directory is inaccessible"
  },
  "checks": [
    {
      "scope": "global",
      "check": "config-parseable",
      "status": "ok",
      "message": "config is valid (5 registered repos)"
    },
    {
      "scope": "workspace/my-feature/bar",
      "check": "origin-url-match",
      "status": "warn",
      "message": "bar: origin URL differs from registered URL",
      "fixable": true,
      "details": {
        "clone_url": "git@github.com:acme/bar.git",
        "registered_url": "https://github.com/acme/bar"
      }
    },
    {
      "scope": "workspace/my-feature/foo",
      "check": "identity-match",
      "status": "warn",
      "message": "foo: origin URL resolves to github.com/acme/foo-renamed but .wsp.yaml says github.com/acme/foo; run `wsp doctor --fix` to record github.com/acme/foo-renamed for this clone",
      "fixable": true,
      "details": {
        "clone_identity": "github.com/acme/foo-renamed",
        "metadata_identity": "github.com/acme/foo"
      }
    }
  ],
  "summary": {
    "total": 9,
    "ok": 7,
    "warn": 2,
    "error": 0,
    "fixed": 0
  }
}
```

### `Errors`
<!-- type: ErrorOutput -->
```json
{
  "error": "repo \"foo\" not found"
}
```

## Shortname Resolution

Repos are identified by `host/owner/repo` (e.g., `github.com/acme/api-gateway`). You can use the shortest unique suffix:
- `api-gateway` if unambiguous
- `acme/api-gateway` to disambiguate from `other-org/api-gateway`

## Directory Layout

```
~/dev/workspaces/<workspace-name>/
  .wsp.yaml              # Workspace metadata
  <repo-name>/          # Local clone for each repo
```

## Common Agent Workflows

### Create a workspace and start working
```bash
wsp registry ls --json                         # See available repos
wsp new my-feature api-gateway user-service    # Create workspace
cd ~/dev/workspaces/my-feature                # Enter workspace
```

### Check what's changed
```bash
wsp st --json          # From inside a workspace
wsp diff --json        # See all diffs
```

### Sync with upstream
```bash
wsp sync --json        # Fetch + rebase all repos
wsp sync --strategy merge --json  # Use merge instead of rebase
```

### Run tests across all repos
```bash
wsp exec my-feature -- make test
```

### Clean up when done
```bash
wsp rm my-feature      # Removes clones + branch (if merged)
wsp rm my-feature -f   # Force remove even if unmerged
```
