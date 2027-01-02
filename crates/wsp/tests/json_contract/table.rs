//! The rows of the `--json` contract: one per non-hidden leaf command, or an
//! exemption with a reason. Pure data, shared by `tests/json_contract.rs`
//! (which runs every row against the binary) and a unit test in `cli/mod.rs`
//! (which checks the rows against the clap tree).

#![allow(dead_code)]

/// The remote every fixture refers to. `insteadOf` in the sandbox's git config
/// points it at a local repository.
pub const REMOTE: &str = "git@test.local:acme/widgets.git";
pub const OTHER_REMOTE: &str = "git@test.local:acme/gadgets.git";
/// Where `registry mv` takes `REMOTE`.
pub const MOVED_REMOTE: &str = "git@test.local:acme-labs/widgets.git";

/// Where an invocation runs.
#[derive(Clone, Copy)]
pub enum In {
    /// A neutral directory that is not a workspace.
    Neutral,
    /// Inside the named workspace, so the workspace is found from the cwd.
    Workspace(&'static str),
}

pub struct Row {
    /// Space-separated command path, as `wsp <path> --help` is typed.
    pub path: &'static str,
    /// Invocations run (in `ok_in`, and required to succeed) just before `ok`,
    /// for rows whose success needs state that an earlier row consumed.
    pub before: &'static [&'static [&'static str]],
    /// An invocation that succeeds. `{dir}` expands to a scratch directory.
    pub ok: &'static [&'static str],
    pub ok_in: In,
    /// An invocation that fails with a runtime error (or a usage error where a
    /// runtime error would need elaborate state). `{dir}` expands as above.
    pub err: &'static [&'static str],
    pub err_in: In,
}

pub const fn row(
    path: &'static str,
    ok: &'static [&'static str],
    ok_in: In,
    err: &'static [&'static str],
    err_in: In,
) -> Row {
    Row {
        path,
        before: &[],
        ok,
        ok_in,
        err,
        err_in,
    }
}

/// A row whose success invocation needs `before` to run first.
pub const fn row_after(
    path: &'static str,
    before: &'static [&'static [&'static str]],
    ok: &'static [&'static str],
    ok_in: In,
    err: &'static [&'static str],
    err_in: In,
) -> Row {
    Row {
        path,
        before,
        ok,
        ok_in,
        err,
        err_in,
    }
}

pub use In::{Neutral, Workspace};

/// Workspaces the fixture creates. `main` holds the repo; the others are
/// consumed by rows that rename, remove or recover them.
pub const MAIN: &str = "main";

#[rustfmt::skip]
pub const ROWS: &[Row] = &[
    // Workspace lifecycle.
    row("new", &["new", "fresh", "--empty"], Neutral, &["new"], Neutral),
    row("cd", &["cd", "main"], Neutral, &["cd", "no-such-workspace"], Neutral),
    row("ls", &["ls"], Neutral, &["ls", "--removed", "--size", "--bogus"], Neutral),
    row("rename", &["rename", "movable", "moved"], Neutral, &["rename", "no-such-workspace", "other"], Neutral),
    row("describe", &["describe", "a description"], Workspace(MAIN), &["describe", "a description"], Neutral),
    row("rm", &["rm", "doomed", "--yes"], Neutral, &["rm"], Neutral),
    row("recover", &["recover", "doomed"], Neutral, &["recover", "no-such-workspace"], Neutral),
    // Repos inside a workspace.
    row("repo add", &["repo", "add", REMOTE, "--no-discover"], Workspace(MAIN), &["repo", "add", REMOTE], Neutral),
    row("repo ls", &["repo", "ls"], Workspace(MAIN), &["repo", "ls"], Neutral),
    row("repo fetch", &["repo", "fetch"], Workspace(MAIN), &["repo", "fetch"], Neutral),
    row("repo setup", &["repo", "setup"], Workspace(MAIN), &["repo", "setup"], Neutral),
    row("repo setup-commands add", &["repo", "setup-commands", "add", "widgets", "--", "true"], Workspace(MAIN), &["repo", "setup-commands", "add", "no-such-repo", "--", "true"], Neutral),
    row("repo setup-commands ls", &["repo", "setup-commands", "ls", "widgets"], Workspace(MAIN), &["repo", "setup-commands", "ls", "no-such-repo"], Workspace(MAIN)),
    row("repo setup-commands rm", &["repo", "setup-commands", "rm", "widgets", "--", "true"], Workspace(MAIN), &["repo", "setup-commands", "rm", "no-such-repo", "--", "true"], Workspace(MAIN)),
    row_after("repo setup-commands clear", &[&["repo", "setup-commands", "add", "widgets", "--", "false"]], &["repo", "setup-commands", "clear", "widgets", "--yes"], Workspace(MAIN), &["repo", "setup-commands", "clear", "no-such-repo"], Workspace(MAIN)),
    // Workflow.
    row("st", &["st"], Workspace(MAIN), &["st", "no-such-workspace"], Neutral),
    row("diff", &["diff"], Workspace(MAIN), &["diff", "no-such-workspace"], Neutral),
    row("log", &["log"], Workspace(MAIN), &["log", "no-such-workspace"], Neutral),
    row("sync", &["sync"], Workspace(MAIN), &["sync", "no-such-workspace"], Neutral),
    row("exec", &["exec", "--", "git", "--version"], Workspace(MAIN), &["exec", "no-such-workspace", "--", "git", "--version"], Neutral),
    row("repo rm", &["repo", "rm", "widgets"], Workspace(MAIN), &["repo", "rm", "widgets"], Neutral),
    // Admin.
    row("registry add", &["registry", "add", OTHER_REMOTE], Neutral, &["registry", "add", "not a url"], Neutral),
    row("registry ls", &["registry", "ls"], Neutral, &["registry", "ls", "--bogus"], Neutral),
    row("template new", &["template", "new", "tpl", "widgets"], Neutral, &["template", "new", "tpl", "no-such-repo"], Neutral),
    row("template ls", &["template", "ls"], Neutral, &["template", "ls", "--bogus"], Neutral),
    row("template show", &["template", "show", "tpl"], Neutral, &["template", "show", "no-such-template"], Neutral),
    row("template export", &["template", "export", "tpl"], Neutral, &["template", "export", "no-such-template"], Neutral),
    row("template import", &["template", "import", "{dir}/import.yaml", "--name", "imported"], Neutral, &["template", "import", "{dir}/missing.yaml"], Neutral),
    row("template rename", &["template", "rename", "imported", "renamed"], Neutral, &["template", "rename", "no-such-template", "other"], Neutral),
    row("template repo add", &["template", "repo", "add", "tpl", "gadgets"], Neutral, &["template", "repo", "add", "no-such-template", "gadgets"], Neutral),
    row("template repo rm", &["template", "repo", "rm", "tpl", "widgets"], Neutral, &["template", "repo", "rm", "no-such-template", "widgets"], Neutral),
    row("template config set", &["template", "config", "set", "tpl", "sync-strategy", "merge"], Neutral, &["template", "config", "set", "no-such-template", "sync-strategy", "merge"], Neutral),
    row("template config get", &["template", "config", "get", "tpl", "sync-strategy"], Neutral, &["template", "config", "get", "no-such-template", "sync-strategy"], Neutral),
    row("template config unset", &["template", "config", "unset", "tpl", "sync-strategy"], Neutral, &["template", "config", "unset", "no-such-template", "sync-strategy"], Neutral),
    row("template agent-md set", &["template", "agent-md", "set", "tpl", "{dir}/agent.md"], Neutral, &["template", "agent-md", "set", "no-such-template", "{dir}/agent.md"], Neutral),
    row("template agent-md unset", &["template", "agent-md", "unset", "tpl"], Neutral, &["template", "agent-md", "unset", "no-such-template"], Neutral),
    row("template setup-commands add", &["template", "setup-commands", "add", "tpl", "test.local/acme/gadgets", "--", "true"], Neutral, &["template", "setup-commands", "add", "no-such-template", "test.local/acme/gadgets", "--", "true"], Neutral),
    row("template setup-commands ls", &["template", "setup-commands", "ls", "tpl", "test.local/acme/gadgets"], Neutral, &["template", "setup-commands", "ls", "no-such-template", "test.local/acme/gadgets"], Neutral),
    row("template setup-commands rm", &["template", "setup-commands", "rm", "tpl", "test.local/acme/gadgets", "--", "true"], Neutral, &["template", "setup-commands", "rm", "no-such-template", "test.local/acme/gadgets", "--", "true"], Neutral),
    row_after("template setup-commands clear", &[&["template", "setup-commands", "add", "tpl", "test.local/acme/gadgets", "--", "false"]], &["template", "setup-commands", "clear", "tpl", "test.local/acme/gadgets"], Neutral, &["template", "setup-commands", "clear", "no-such-template", "test.local/acme/gadgets"], Neutral),
    row("template rm", &["template", "rm", "tpl"], Neutral, &["template", "rm", "no-such-template"], Neutral),
    row("registry mv", &["registry", "mv", "widgets", MOVED_REMOTE], Neutral, &["registry", "mv", "no-such-repo", MOVED_REMOTE], Neutral),
    row("registry rm", &["registry", "rm", "gadgets"], Neutral, &["registry", "rm", "no-such-repo"], Neutral),
    row("config ls", &["config", "ls"], Neutral, &["config", "ls", "--bogus"], Neutral),
    row("config get", &["config", "get", "branch-prefix"], Neutral, &["config", "get", "no-such-key"], Neutral),
    row("config set", &["config", "set", "branch-prefix", "jc", "--global"], Neutral, &["config", "set", "no-such-key", "x", "--global"], Neutral),
    row("config unset", &["config", "unset", "sync-strategy", "--global"], Neutral, &["config", "unset", "no-such-key", "--global"], Neutral),
    row("doctor", &["doctor"], Neutral, &["doctor", "--bogus"], Neutral),
    row("skill show", &["skill", "show", "wsp-report"], Neutral, &["skill", "show", "no-such-skill"], Neutral),
];

/// Commands that do not answer with JSON, and why. Each is a known gap rather
/// than a design: the contract is "every command", and these are the debt.
/// They have no `--schema` either, since there is no JSON for it to describe.
pub const EXEMPT: &[(&str, &str)] = &[
    (
        "whatsnew",
        "prints the release notes as prose; --json is accepted and ignored",
    ),
    (
        "completion",
        "prints a shell script that the shell evaluates, so the payload is the output",
    ),
    (
        "help",
        "prints help text for a command or topic; --json is accepted and ignored for the command form",
    ),
    (
        "init",
        "interactive: without a TTY it fails, and `--print-sample` prints raw YAML even under --json",
    ),
    (
        "setup",
        "interactive; without a TTY it prints nothing and exits 0, which no JSON row can assert",
    ),
];
