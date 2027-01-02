# Usage

Full command reference and configuration guide for `wsp`.

## Output paging

On an interactive terminal, `wsp diff`, `wsp log`, `wsp whatsnew`, and explicit
`wsp help` documents open in a pager. Redirected output and `--json` are never
paged automatically. Clap's `--help` output remains direct unless paging is
explicitly requested.

`diff` and `log` follow Git's global pager configuration: `GIT_PAGER`, then
`pager.diff` or `pager.log`, `core.pager`, `PAGER`, and Git's default pager.
Repository-local pager configuration is not used for a combined workspace
document. `whatsnew` and help use `PAGER`, falling back to `less -F` so output
that fits on one screen exits automatically, including when `LESS` is set.

Use `--no-pager` to force direct output. `--paginate` forces paging for help,
diffs, logs, release notes, repository/template/workspace lists, template
details, status, config listings, setup-command listings, and `sync --dry-run`.
Live `exec`/`fetch`/`sync`/`doctor` output, mutations, generated completions or
YAML, and machine-oriented values such as paths and individual config values
remain direct. These global flags may appear before or after the subcommand.

## Registry

### `wsp registry add <url>`

Register a repository and create its bare mirror.

```
$ wsp registry add git@github.com:acme/api-gateway.git
Cloning git@github.com:acme/api-gateway.git...
Registered github.com/acme/api-gateway
```

#### Local repositories

The argument may also be a directory on this machine: an absolute path,
a relative one (`./demo.git`, `../x`), `~/demo.git`, a `file:///` URL, or a
symlink to any of these. wsp resolves it to the real absolute path once, and
stores that path as the repository's URL.

```
$ wsp registry add ./demo.git
Registered demo (local) from /srv/git/demo.git (this machine only)
```

A local repository is identified as `local/<hash>/<name>`, but messages meant to
be read call it `<name> (local)`; `--json` output, `wsp registry ls` and the
commands that take an identity keep the whole thing. The hash is the first
12 hex digits of the SHA-256 of the absolute path, so every spelling of one
directory is one repository, and two directories with the same name stay
distinct. `<name>` is the directory name with `.git` removed and anything other
than letters, digits, `.`, `_` and `-` replaced by `_`. `wsp registry ls` shows
the short name (`demo`) and the stored path, which tells apart two local
repositories whose messages both read `demo (local)`. The host `local` is reserved; a
hosted URL such as `git@local:a/b.git` is refused.

Everything else works as for a hosted repository: wsp keeps a mirror,
`wsp new` clones from it, and the clone's `origin` is your path, so the clone
looks like an ordinary `git clone` of that directory. `wsp sync` and
`wsp repo fetch` pick up commits you add to the source, and `wsp rm` applies the
usual unsaved-work checks.

Things to know:

- **Not portable.** The path is machine-specific. A `.wsp.yaml` or registry
  copied to another machine names a directory that may not exist there. The
  same path on another machine gives the same identity, so workspaces
  interoperate where a mount lives at the same place.
- **The path is the identity.** If the repository moves, wsp cannot find it:
  `wsp sync` reports a fetch failure for that repo (existing clones keep
  working from the mirror), and `wsp doctor` reports `local-repo-missing`.
  To recover, run `wsp registry mv <old> <new path>`.
- **The repository must be owned by you.** wsp runs git without your global
  config, so `safe.directory` is not honoured, and git refuses a repository
  owned by another user ("detected dubious ownership"). Fix the ownership.
- A directory inside wsp's own data directory (mirrors, workspaces, gc,
  templates) is refused.
- A bare name such as `demo.git` is not treated as a path, because it is
  indistinguishable from a repo name. Write `./demo.git`.

If you need a name that survives moving the repository, or is the same on every
machine, register a placeholder hosted URL and map it to the path with Git's
`url.<base>.insteadOf`. wsp keeps the placeholder as the registered URL and the
clone's `origin`, and only Git's connection changes (see `wsp repo add` below):

```
$ git config --global url."/srv/git/".insteadOf "git@local.test:me/"
$ wsp registry add git@local.test:me/demo.git
```

### `wsp registry ls`

List all registered repositories.

```
$ wsp registry ls
  github.com/acme/api-gateway [api-gateway]  (git@github.com:acme/api-gateway.git)
  github.com/acme/user-service [user-service]  (git@github.com:acme/user-service.git)
```

Shows identity, shortname (in brackets), and URL.

### `wsp registry mv <repo> <destination>`

Follow a repository that moved: transferred to another owner, renamed, or moved
to another host or directory. Move it there first; this command only updates
wsp and your clones. Alias: `move`.

```
$ wsp registry mv api-gateway acme-labs/api-gateway
Moved github.com/acme/api-gateway to git@github.com:acme-labs/api-gateway.git
  workspaces: add-billing
  templates: backend
```

The destination is a full URL, a local path, or `owner/repo` for a move within
the same host, which keeps the protocol of the registered URL.

wsp mirrors the new address, then updates:

- the registry entry, keeping its setup commands and settings
- every template that lists the repo
- every workspace that contains it: `.wsp.yaml`, and `origin` in the clone. The
  clone keeps its directory, branches, uncommitted work, and its own choice of
  SSH or HTTPS when the host is unchanged.

Nothing changes if the new address cannot be cloned, or shares no commits with
the old one (`--force` overrides the second check). A clone whose `origin` you
pointed somewhere else is left alone and reported, and the command exits 1. If a
move is interrupted, run it again.

Removed workspaces still waiting for garbage collection are not updated. After
recovering one, run `git remote set-url origin <url>` in the clone and
`wsp doctor --fix` in the workspace.

### `wsp registry rm <name>`

Remove a repository and delete its bare mirror. Accepts a shortname.

```
$ wsp registry rm api-gateway
Removing mirror for github.com/acme/api-gateway...
Removed github.com/acme/api-gateway
```

## Templates

Templates are sharable workspace definitions — a named set of repos and
optional settings. They replace the older "groups" feature.

### `wsp template new <name> [repos...]`

Create a named template from repos or derive from an existing workspace.

```
$ wsp template new backend api-gateway user-service
Created template "backend" with 2 repos
```

Derive from a workspace:

```
$ wsp template new backend -w add-billing
Created template "backend" from workspace "add-billing"
```

### `wsp template ls`

List all templates.

```
$ wsp template ls
  backend (2 repos)
  frontend (1 repos)
```

### `wsp template show <name>`

Show the repos and config in a template.

```
$ wsp template show backend
Template "backend":
  github.com/acme/api-gateway
  github.com/acme/user-service
```

### `wsp template repo add <name> <repos...>`

Add repos to a template. Idempotent — repos already present are skipped with a
warning.

```
$ wsp template repo add backend git@github.com:acme/proto.git
Template "backend":
  github.com/acme/api-gateway
  github.com/acme/user-service
  github.com/acme/proto
```

### `wsp template repo rm <name> <repos...>`

Remove repos from a template. Accepts URLs, identities, or shortnames.

```
$ wsp template repo rm backend proto
Template "backend":
  github.com/acme/api-gateway
  github.com/acme/user-service
```

### `wsp template config set <name> <key> <value>`

Set a template config override. Template config overrides global config when
creating workspaces from the template.

```
$ wsp template config set backend sync-strategy merge
template "backend": sync-strategy = merge
```

**Valid template config keys:**

| Key pattern              | Value          |
|--------------------------|----------------|
| `sync-strategy`          | `rebase` or `merge` |
| `language-integrations.<name>` | `true` or `false` |
| `git_config.<key>`       | string         |

Hyphens and underscores are interchangeable in key names (e.g., `git_config.` and
`git-config.` are equivalent).

### `wsp template config get <name> <key>`

Get a template config value. Returns `(not set)` for absent keys.

### `wsp template config unset <name> <key>`

Remove a template config override.

### `wsp template agent-md set <name> <path>`

Set AGENTS.md content for a template from a file. Use `-` for stdin.

```
$ wsp template agent-md set backend ./project-rules.md
template "backend": agent-md set

$ echo "# Rules" | wsp template agent-md set backend -
template "backend": agent-md set
```

### `wsp template agent-md unset <name>`

Clear AGENTS.md content from a template.

### `wsp template rm <name>`

Remove a template. Does not affect workspaces created from it.

### `wsp template export <name>`

Export a template as a shareable `.wsp.yaml` file.

```
$ wsp template export backend
Wrote backend.wsp.yaml
```

## Config

### `wsp config get <key>`

Get a config value.

### `wsp config set <key> <value>`

Set a config value.

### `wsp config unset <key>`

Unset a config value.

### `wsp config ls`

List all config values.

**Available keys:**

| Key              | Description                                                  |
|------------------|--------------------------------------------------------------|
| `branch-prefix`  | Prefix prepended to workspace branch names (`prefix/name`)  |
| `workspaces-dir` | Override the default workspaces directory (`~/dev/workspaces`) |
| `language-integrations.go` | Auto-generate `go.work` when `go.mod` is detected (`true`/`false`). A `go.work` that wsp did not generate is left alone |
| `agent-md`       | Auto-generate `AGENTS.md` in workspaces (`true`/`false`, default `true`) |
| `gc.retention-days` | Days to keep removed workspaces before permanent deletion (default `7`) |

## Shell integration

### `wsp completion <shell>`

Output shell integration script. Supports `zsh`, `bash`, and `fish`.

```bash
# zsh (~/.zshrc)
eval "$(wsp completion zsh)"

# bash (~/.bashrc)
eval "$(wsp completion bash)"

# fish (~/.config/fish/config.fish)
wsp completion fish | source
```

This provides:

- Tab completion for workspace names, repo shortnames, and template names
- Auto-cd into the workspace directory after `wsp new`
- Auto-cd out of a workspace directory before `wsp rm` if you're inside it
- All other subcommands pass through to the binary unchanged

## Workspaces

### `wsp new <workspace> [repos...] [-t template]`

Create a workspace. Each listed repo gets a local clone checked out to a branch
matching the workspace name.

| Flag             | Description                   |
|------------------|-------------------------------|
| `-t, --template` | Include repos from a template |
| `-w, --workspace` | Derive repos from an existing workspace |
| `-f, --file`     | Create from a `.wsp.yaml` file |

```
$ wsp new add-billing -t backend web-app proto
Creating workspace "add-billing" with 4 repos...
Workspace created: /Users/you/dev/workspaces/add-billing
```

### `wsp repo add [repos...] [-t template]`

Add repos to the current workspace. Must be run from inside a workspace
directory. A registered identity uses the shared mirror as usual. A Git URL
or a local path (see `wsp registry add`) can also be added directly, including in an isolated mounted workspace with no
accessible wsp data directory. Direct adds clone from the supplied URL and retain it as that clone’s `origin`; they do not create a registry entry or shared mirror.
Re-running the same add later on a host preserves that workspace-local member.
Git `url.*.insteadOf` rules apply to direct clones, direct fetches, and mirror
network fetches. wsp keeps the URL you supplied in the registry and clone's
`origin`; a machine's rewrite only changes where Git connects. The sandbox
needs its own matching Git configuration and credentials for that transport
to work there.

`wsp new` also captures every current registry identity and URL in the workspace's
`.wsp.yaml`. In a sandbox without the global registry, `wsp repo add <name>`
resolves an unambiguous captured name and clones directly from its URL. The
snapshot may contain private repository URLs, so treat `.wsp.yaml` as workspace
data when choosing what to mount or share. It does not include Git credentials
stored outside the registry. Names registered after workspace creation need a
refresh on the host; otherwise use a full Git URL in the sandbox.

| Flag             | Description                   |
|------------------|-------------------------------|
| `-t, --template` | Include repos from a template |

```
$ cd ~/dev/workspaces/add-billing
$ wsp repo add proto
Adding 1 repos to workspace...
Done.
```

`wsp doctor --fix` also works inside an isolated workspace. It repairs
workspace-owned metadata, guidance files, and legacy clone remotes or fetch
refspecs without creating or changing global wsp state. Host-only checks are
reported as skipped. When the host registry is readable, including read-only,
`doctor` compares its URLs with the captured list and `--fix` refreshes that
list. Without a readable registry, it preserves the captured URLs; return to
the host to refresh them.
Like other doctor repairs, `--fix` repairs every fixable issue it can inspect.
Existing workspace members and their clones stay as they are.

### `wsp repo rm <repos...> [-f]`

Remove repos from the current workspace. It works for workspace-local members
without global registry access.

The clone is deleted, not moved to gc, so `wsp recover` cannot bring it back.
Removal is refused, naming what would be lost, if the clone has uncommitted or
untracked files, a stash, or a local branch with commits that are not on
`origin`. It is also refused if Git cannot answer one of these checks. Use
`--force` to remove it anyway. Ignored files are not checked.

### `wsp repo ls`

List repos in the current workspace.

### `wsp repo setup [repos...] [--force]`

Run setup commands declared in a repo's `.wsp.yaml`. Prompts for approval if
not already approved; skips silently in non-interactive environments.

| Flag        | Description                                      |
|-------------|--------------------------------------------------|
| `--force`   | Re-prompt even if commands are already approved  |

```
$ wsp repo setup
Setup commands for github.com/acme/api-gateway:
  task setup
  lefthook install
Run these commands? [y/N] y
  $ task setup
  $ lefthook install
Setup complete: 1 ran, 0 skipped.
```

Repos with no `setup_commands` in their `.wsp.yaml` are silently skipped.
When no repos are given, runs for all repos in the current workspace that
have `setup_commands`.

### `wsp repo fetch [--all] [--prune]`

Fetch updates for repos. Runs in parallel.

| Flag      | Description              |
|-----------|--------------------------|
| `--all`   | Fetch all registered repos (requires global registry access) |
| `--prune` | Prune stale remote branches |

Without `--all`, fetches members of the current workspace. When its shared
mirror is unavailable, it fetches each clone's existing `origin` directly;
this never creates or updates global mirror or registry state. `wsp sync`
uses the same transport choice.

### `wsp ls [--removed]`

List workspaces.

| Flag         | Description                                              |
|--------------|----------------------------------------------------------|
| `--removed`  | List removed workspaces `wsp recover` can still restore   |
| `-t`         | Sort by last used, newest first                          |
| `-U`         | Sort by creation date, newest first                      |
| `-r`         | Reverse the sort order                                   |

```
$ wsp ls
NAME         BRANCH       REPOS  CREATED  DESCRIPTION
add-billing  add-billing  3      2h ago   stripe v3 migration
fix-auth     fix-auth     2      3d ago

1 removed workspace recoverable (wsp ls --removed)
```

`--removed` swaps the last two columns for when the workspace went and how
long is left to restore it, soonest to expire first. `-t`, `-U`, and `-r` work
here too, sorting by removal time since removed workspaces have no creation
date:

```
$ wsp ls --removed
NAME         BRANCH       REPOS  REMOVED  EXPIRES
old-feature  old-feature  2      3d ago   in 4d
```

The footer on plain `wsp ls` names the workspace when it is within a day of
expiring. With `gc.retention-days` set to `0`, nothing expires and the
`EXPIRES` column reads `never`.

Use `-q` or `--quiet` to print one workspace name per line for direct shell
composition. Programmatic consumers should continue to use `--json` rather
than parsing quiet text output.

### `wsp st [workspace]`

Show git branch and working tree status for every repo in a workspace. If no
workspace name is given, detects the current workspace from the working
directory.

```
$ wsp st add-billing
Workspace: add-billing  Branch: add-billing

[api-gateway  ]  (add-billing)  3 ahead  2 files changed
[user-service ]  (add-billing)  clean
```

### `wsp diff [workspace] [-- args]`

Show `git diff` across all repos in a workspace. Extra arguments after `--` are
passed through to `git diff`. On an interactive terminal, the combined diff is
shown in Git's globally configured pager.

### `wsp log [workspace] [-- args]`

Show `git log` across all repos in a workspace. Extra arguments after `--` are
passed through to `git log`. Interactive output uses Git's globally configured
log pager.

### `wsp sync [workspace]`

Fetch and rebase (default) or merge all repos in a workspace.

If a conflict occurs, the repo is left mid-rebase/merge and sync continues with
the remaining repos. Resolve the conflict with git, then run `wsp sync` again.
It continues resolved operations on the workspace branch, reports unresolved repos
as paused, and syncs clean repos in the same pass. A failed mirror refresh leaves
that repository untouched rather than syncing against stale refs. Use
`--abort --yes` to cancel all in-progress operations non-interactively.

| Flag                | Description                                                        |
|---------------------|--------------------------------------------------------------------|
| `--strategy merge`  | Use merge instead of rebase                                        |
| `--abort`           | Abort an in-progress rebase/merge across all repos                 |
| `-y, --yes`         | Skip the confirmation prompt for `--abort`                         |
| `--dry-run`         | Preview actions without executing                                  |

**Exit codes:**

| Code | Meaning                                                              |
|------|----------------------------------------------------------------------|
| 0    | All repos synced cleanly                                             |
| 1    | Hard failure (network error, missing branch, etc.)                   |
| 2    | One or more repos paused with unresolved conflicts (resumable)       |

Note: `wsp` uses exit code 2 to signal a *paused/resumable* state. Some POSIX
tools (`grep`, `diff`, bash builtins) use exit 2 for *usage errors* — `wsp`
differs here. Use exit 2 as the signal that the operation needs human attention
before it can complete.

### `wsp rm [workspace...] [-f]`

Remove one or more workspaces. Each workspace is removed atomically in the
order given. If one fails, completed removals stay removed and later names are
not attempted. With no workspace name, detects the current workspace from the
working directory.

To remove explicitly selected workspaces:

```
$ wsp rm alpha beta
```

Removal blocks if any repo has uncommitted work or unmerged branches. It
detects squash-merged branches automatically. It also blocks if the directory
has contents but no `.wsp.yaml`, because nothing in it can be checked.

Removed workspaces are recoverable with `wsp recover <name>` (kept for 7 days
by default). `wsp ls --removed` lists them.

| Flag            | Description                              |
|-----------------|------------------------------------------|
| `-f, --force`   | Remove even if a safety check fails      |

```
$ wsp rm add-billing
Removing workspace "add-billing"...
Workspace "add-billing" removed.
```

### `wsp recover <workspace>`

Restore a removed workspace to its original location, and cd into it — the
mirror of `wsp new`. Only the most recent removal of a given name is restored.

If something is already at that location, `wsp recover` leaves it alone and
exits with an error. Move or rename it, then run the command again. Only an
empty directory is replaced.

The name is required. `wsp recover` on its own is an error pointing at
`wsp ls --removed`, which is where you find what can be restored.

```
$ wsp recover add-billing
Workspace "add-billing" restored.
```

### `wsp rename <old> <new>`

Rename a workspace.

### `wsp exec <workspace> -- <command...>`

Run a command in every repo directory of a workspace.

```
$ wsp exec add-billing -- make test
==> [api-gateway] make test
ok

==> [user-service] make test
ok
```

### `wsp cd <workspace>`

Change directory into a workspace. Requires shell integration. Navigation does
not fetch or modify repositories. Run `wsp repo fetch` or `wsp sync` from the
workspace when you want to update remote-tracking branches.

## Branch prefix

Set a global prefix so every workspace branch is created under your namespace:

```
$ wsp config set branch-prefix myname

$ wsp new fix-billing api-gateway
Creating workspace "fix-billing" (branch: myname/fix-billing) with 1 repos...

$ cd ~/dev/workspaces/fix-billing/api-gateway
$ git branch
* myname/fix-billing
```

The workspace directory name stays `fix-billing` -- only the git branch gets
the prefix.

## Shortname resolution

Repos are identified by their full identity (`host/owner/repo`). When names are
unambiguous, `wsp` lets you use shorter names.

| Registered repos                                          | Input         | Resolves to                    |
|-----------------------------------------------------------|---------------|--------------------------------|
| `github.com/acme/api-gateway`, `github.com/acme/web-app` | `api-gateway` | `github.com/acme/api-gateway`  |
| `github.com/acme/utils`, `github.com/other/utils`        | `utils`       | error: ambiguous               |
| `github.com/acme/utils`, `github.com/other/utils`        | `acme/utils`  | `github.com/acme/utils`        |

Resolution walks identity segments right to left and picks the shortest suffix
that uniquely matches one registered repo. If ambiguous, provide more segments.

## Workspace detection

`wsp repo add` and `wsp st` (without arguments) detect the current workspace by
walking up from the working directory until they find a `.wsp.yaml` file:

```
$ cd ~/dev/workspaces/add-billing/api-gateway/src
$ wsp st
Workspace: add-billing  Branch: add-billing
...
```

## Data layout

### Data directory

All `wsp` data is stored under `~/.local/share/wsp/`. Respects `XDG_DATA_HOME`.

```
~/.local/share/wsp/
  config.yaml           registered repos, templates, settings
  approvals.yaml        approved setup_commands decisions (keyed by hash)
  templates/            saved workspace templates
  mirrors/              bare git clones
  gc/                   deferred deletions (recoverable)
```

### Workspaces directory

Workspaces are created under `~/dev/workspaces/` by default. Override with
`wsp config set workspaces-dir /path/to/dir`.

### `.wsp.yaml` format

```yaml
name: add-billing
branch: add-billing
repos:
  github.com/acme/api-gateway:
    url: git@github.com:acme/api-gateway.git
  github.com/acme/user-service:
    url: git@github.com:acme/user-service.git
config:
  language_integrations:
    go: true
created: 2025-06-15T11:00:00Z
```

The `url` field captures the URL used at creation time, making the file
shareable as a template. Any `.wsp.yaml` can be used to create a new workspace
via `wsp new -f path/to/.wsp.yaml`.

#### Per-repo `.wsp.yaml` — `setup_commands`

Individual repos can declare post-clone setup commands in their own `.wsp.yaml`
(checked into the repo root, not the workspace root):

```yaml
setup_commands:
  - task setup
  - lefthook install
```

`wsp` runs these after cloning the repo into a workspace. Because
`setup_commands` allows arbitrary shell execution, `wsp` shows the commands
and prompts for approval before running (like `direnv allow`):

```
Setup commands for github.com/acme/api-gateway:
  task setup
  lefthook install
Run these commands? [y/N]
```

- **`y`** — allow and run; future clones skip the prompt automatically
- **`N` / Enter** — skip

Approvals are stored by a SHA-256 hash of the command list in
`~/.local/share/wsp/approvals.yaml`. If the command list changes (e.g. a new
step is added upstream), `wsp` re-prompts automatically.

In non-interactive environments (CI, pipes), `wsp` skips setup commands and
prints a notice. Run `wsp repo setup` manually to approve and execute them.

`wsp doctor` (check W15) warns when a repo has unapproved setup commands.
`wsp doctor --fix` invokes the interactive approval flow.

### `config.yaml` format

```yaml
branch_prefix: myname

repos:
  github.com/acme/api-gateway:
    url: git@github.com:acme/api-gateway.git
    added: 2025-06-15T10:30:00Z
  github.com/acme/user-service:
    url: git@github.com:acme/user-service.git
    added: 2025-06-15T10:31:00Z
```
