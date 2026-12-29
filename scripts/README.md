# scripts

## Smoke tests

`smoke.sh` and `smoke.ps1` run on every pull request (offline, from `ci.yml`),
in CI before every release is tagged (in full, from `smoke.yml` —
`global-artifacts-jobs` in `dist-workspace.toml` makes `host` wait on them), and
locally via `just smoke`. A failure at release time means no tag and no release.

They are deliberately shallow — "does the published binary work at all". Deep
behavioural coverage belongs in the e2e suite (#69); as that grows, these
should shrink to what only an artifact check can catch.

Two scripts, same checks: `smoke.sh` (macOS/Linux) and `smoke.ps1` (Windows).
`test_the_smoke_scripts_check_the_same_things` compares their `ok`/`Ok` labels
and fails if they drift, so the labels are an interface: keep them identical,
and register anything genuinely dialect-specific in that test's `DIALECT_ONLY`
with a reason.

## Enforced workspace confinement

`confinement.sh` and `confinement.ps1` are separate, mandatory CI gates for a
workspace-local operation under a real platform boundary. They run a release
binary rather than treating unavailable `$HOME` or an absent XDG directory as
evidence of isolation. The broader workspace-local command matrix is covered
by the Rust integration suites.

On Linux, the integration fixture starts Bubblewrap with a fresh `tmpfs` root.
It binds only the workspace, an empty read-only `/tmp`, `wsp`, Git, Git's
helper directory, and the dynamic-library/runtime directories those binaries
need. It never mounts the host root, home directories, `/var`, `/etc`, `/proc`,
or host data directories. The test asserts those paths are absent before exercising
workspace-local reads, direct fetch, and sync.

On macOS, `confinement.sh` creates a unique local account with `sysadminctl` and
runs the copied release binary as that account. The fixture workspace and copied
binary are the only child-owned paths. The runner owns the global store, sibling,
and unlisted canaries with private permissions; the script proves the child cannot
read or create each protected canary before it invokes `wsp`, then verifies they
remain unchanged. This is a POSIX distinct-principal authority gate rather than an
exact filesystem allowlist.

On Windows, `confinement.ps1` creates a unique local account and executes the
copied release binary under that account. It grants the account modify access to
the fixture workspace and read/execute access to the copied binary only. The
runner retains the global, sibling, and unlisted canaries under private ACLs. The
child explicitly proves each protected path cannot be read or created before it
invokes `wsp`, and the parent verifies that every canary remains unchanged. This
is a distinct-principal authority gate rather than an exact filesystem allowlist.


Both scripts fail when their backend cannot be used. They are intentionally
not smoke tests and must not gain a skip path: a missing enforced-confinement
facility is an unmet release gate.

    just smoke                       # against ./target/release/wsp
    just smoke path/to/wsp           # against a downloaded artifact

    ./scripts/smoke.sh  --wsp ./wsp     --expect-version 0.19.0-rc.1
    ./scripts/smoke.ps1 -Wsp .\wsp.exe -ExpectVersion 0.19.0-rc.1

Both have run and passed on their target platforms, `smoke.ps1` on the Windows
runner during a real release.

## What they do

Run a real `wsp` binary end to end. Use it to check a release build before
trusting it — especially on Windows, where CI builds the binary but never runs
a workflow with it.

Without cloning (Windows shown; adapt the URL for `smoke.sh`):

```powershell
gh release download v0.19.0-rc.1 -p "wsp-x86_64-pc-windows-msvc.zip"
Expand-Archive wsp-x86_64-pc-windows-msvc.zip -DestinationPath .\wsp-rc
irm https://raw.githubusercontent.com/jganoff/wsp/test/smoke-script/scripts/smoke.ps1 -OutFile smoke.ps1
./smoke.ps1 -Wsp .\wsp-rc\wsp.exe -ExpectVersion 0.19.0-rc.1
```

| Flag | |
|---|---|
| `--wsp` / `-Wsp` | path to the binary (required) |
| `--expect-version` / `-ExpectVersion` | fail unless `--version` and `wsp whatsnew` both mention it |
| `--offline` / `-Offline` | skip the network half |

One `ok`/`FAIL` line per check; non-zero exit if any fail.

**They sandbox themselves.** `XDG_DATA_HOME` points at a temp directory and
`workspaces-dir` is set inside it, so your registry, mirrors, and workspaces
are untouched. Cleanup runs in a `finally`/`trap`, so a mid-run failure still
leaves nothing behind.

`XDG_DATA_HOME` alone is not enough: commands detect the workspace from the
working directory, so the scripts also `cd` somewhere neutral. Without that,
running from inside a real workspace makes `doctor` inspect *that* one.

**Checks.** Offline: `--version`, `--help`, `doctor`, `ls`, and
shell completion — asserting the output contains `wsp` *and* parses
(`bash -n` / `zsh -n`, or the PowerShell parser), since a string match alone
would accept malformed output. `smoke.sh` checks whichever of bash/zsh are
installed and skips the rest. With `--expect-version`, also that
`wsp whatsnew` mentions it, proving the notes were compiled into the binary.

Guidance checks create an empty workspace, require a regular `CLAUDE.md` with
the exact `@AGENTS.md` import, repair a missing import through `doctor --fix`
while preserving `AGENTS.md`, and remove the workspace without `--force`.
They also turn the skills into what an older wsp left (full text under
`.claude/skills`, a skill missing under `.agents/skills`), require `doctor` to
name both files without rewriting them, and require `doctor --fix` to restore
the stubs while leaving a user-added skill alone.
Unit tests cover generated-symlink migration and preservation of user content.

Then the whole removal/recovery path (`new --empty`, `rm`, `ls --removed`,
`recover`), `help gc`, `init --print-sample`, a `template` round-trip against an
unregistered URL that is never cloned, and — on one `--empty` workspace —
`describe` reaching the `ls` listing, `cd` printing a real workspace path
without shell integration, and `rename` moving the directory on disk. A local
clone with a newer mirror verifies that `cd` invokes no Git commands and leaves
tracking refs and `FETCH_HEAD` unchanged. Git Trace2 has a positive control;
these checks use no timing threshold and need no network.

With network: register a repo, `new`, confirm the clone exists on disk, and run
`st`. The scripts then remove HOME and the wsp data directory for `repo add` of
a second, unregistered URL. They assert the clone succeeds through its direct
origin without creating global state, then restore host access and retry the
same add. The retry must recognize the durable workspace member without
registering it; `doctor` must accept that unregistered member. One local commit
then becomes the fixture for the rest: `diff` shows the change, `log` shows the
unpushed commit, `exec` reports the workspace branch from inside each clone,
`sync` fast-forwards a branch deliberately rewound behind upstream, and `rm`
refuses the workspace until `--force`.

The offline half is the one that runs on PRs, so a check belongs there unless it
genuinely needs a clone.

### Adding a check

Four things that are easy to get wrong, each learned the hard way:

- **Assert a presence, not only an absence.** A check that something is *gone*
  is satisfied by a binary that does nothing at all. `template rm` removes one
  template and asserts the other survives, for exactly this reason. Run your
  check against a stub (`#!/bin/sh` + `exit 0`) and make sure it fails.
- **Leave no state behind.** `doctor` runs later and exits non-zero on
  warnings, so a stray template or workspace surfaces as an unrelated failure
  several checks away. Both `doctor` checks print what they objected to, which
  is usually the real answer.
- **Put the output in the failure message** when the check cannot say why it
  failed on its own. `grep`-for-a-known-string is self-explanatory; an exit
  status is not.
- **Run both scripts before pushing**, including the PowerShell twin —
  `brew install powershell`, then `pwsh scripts/smoke.ps1 -Wsp
  ./target/release/wsp -Offline`. Quoting and exit-status mistakes do not
  survive a real run, and `smoke.ps1` otherwise only ever executes in CI.

Interactive commands are testable: force a non-TTY stdin (`< /dev/null`, or an
empty-string pipe in PowerShell) and the command takes its non-interactive
path. That is what makes a check unable to hang, not what makes it able to.
For prompt wording itself, `smoke.sh` uses `script` to give `wsp rm` a real PTY
and declines the prompt. The Windows twin checks the named non-TTY error and
that the current and later batch items remain untouched.

**The network half uses real remotes on purpose** — that is what a user does,
and it is the point of validating a release. It clones `octocat/Hello-World`
and `octocat/Spoon-Knife`: small, public, no auth.

That is a choice, not a constraint. `registry add` accepts a local bare
repository, which is what the offline half uses, and a `git daemon` on
localhost also works. Both are hermetic and both are written up in #69 for the
e2e suite, where flakiness would actually matter.

Start with `--offline` / `-Offline` on a new platform. It is fast and separates
"does this binary run at all" from "does the whole workflow work".

### In CI

On pull requests, the `test-linux` and `test-cross` jobs in `ci.yml` run both
scripts with `--offline` / `-Offline` against the `cargo build --release` binary
those jobs already produce. A step there rather than a job of its own: the build
and the rust-cache restore are already paid for, so it costs about a second and
no extra runner. This is the only place `smoke.ps1` is executed before a
release, which is most of the point.

At release time, `.github/workflows/smoke.yml` runs the full scripts on
ubuntu/macOS/Windows against the binaries built earlier in the same release run,
before anything is tagged. It stays release-only because it takes a `plan` and
downloads release archives, neither of which a pull request has.

It is wired in with `global-artifacts-jobs`, not `host-jobs`. That matters:
`host-jobs` generates a job with the same dependencies as `host`, so the two
race and the tag is created regardless of the outcome. `global-artifacts-jobs`
inserts upstream, giving `host: needs [..., custom-smoke]`.

On Linux the smoke binary is the one the shell installer installs. The installer
is a global artifact and the hook gives `smoke` no dependency on the job that
builds it, so `smoke.yml` has its own `installer` job: it runs the same
`dist build --artifacts=global` over the run's archives and hands
`wsp-installer.sh` to the Linux legs. Its upload must not be named `artifacts-*`,
or `host` would publish it.

Only three of the five build targets have runners, so `aarch64-unknown-linux-gnu`
and `aarch64-pc-windows-msvc` are built but never smoke-tested.

## Release notes

Drafting release notes is not a script. It is `cargo xtask release-notes`,
reachable as `just whatsnew-draft`, and lives in `crates/xtask` — repo
automation, never shipped. See `RELEASING.md`.
