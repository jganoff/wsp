use std::path::PathBuf;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Pure string helpers (no rendering deps)
// ---------------------------------------------------------------------------

pub fn format_repo_status(
    ahead: u32,
    behind: u32,
    modified: u32,
    has_upstream: bool,
    expected_branch: &Option<String>,
) -> String {
    let mut parts = Vec::new();
    if let Some(expected) = expected_branch {
        parts.push(format!("not on workspace branch ({})", expected));
    }
    if ahead > 0 {
        if has_upstream {
            parts.push(format!("{} ahead", ahead));
        } else {
            parts.push(format!("{} ahead (no upstream)", ahead));
        }
    }
    if behind > 0 {
        parts.push(format!("{} behind", behind));
    }
    if modified > 0 {
        parts.push(format!("{} modified", modified));
    }
    if parts.is_empty() {
        return "clean".to_string();
    }
    parts.join(", ")
}

pub fn format_error(err: &dyn std::fmt::Display) -> String {
    format!("ERROR: {}", err)
}

// ---------------------------------------------------------------------------
// JSON-serializable output types
// ---------------------------------------------------------------------------

/// The repos registered in the global registry (`wsp registry ls`).
#[derive(Serialize, JsonSchema)]
pub struct RepoListOutput {
    /// Every registered repo.
    pub repos: Vec<RepoListEntry>,
}

/// One registered repo.
#[derive(Serialize, JsonSchema)]
pub struct RepoListEntry {
    /// Canonical `host/owner/repo` name that identifies the repo everywhere.
    pub identity: String,
    /// Shortest unique suffix of `identity`, accepted wherever a repo is named.
    pub shortname: String,
    /// The clone URL the repo was registered with.
    pub url: String,
}

/// The saved templates (`wsp template ls`).
#[derive(Serialize, JsonSchema)]
pub struct TemplateListOutput {
    /// Every template.
    pub templates: Vec<TemplateListEntry>,
}

/// One saved template.
#[derive(Serialize, JsonSchema)]
pub struct TemplateListEntry {
    /// Template name, as passed to `wsp new --template`.
    pub name: String,
    /// How many repos the template includes.
    pub repo_count: usize,
}

/// One template's repos (`wsp template show`).
#[derive(Serialize, JsonSchema)]
pub struct TemplateShowOutput {
    /// Template name.
    pub name: String,
    /// The repos a workspace created from this template starts with.
    pub repos: Vec<TemplateShowRepo>,
}

/// One repo in a template.
#[derive(Serialize, JsonSchema)]
pub struct TemplateShowRepo {
    /// Clone URL stored in the template.
    pub url: String,
    /// Canonical `host/owner/repo` name derived from `url`.
    pub identity: String,
}

// An enum rather than a string because the text renderer selects the whole
// column layout from it: a typo in a string literal would silently print
// removed workspaces under `Created`/`Description` headers.
/// Which set a `wsp ls` listing covers.
#[derive(Serialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum ListState {
    /// Workspaces that exist now (`wsp ls`).
    Active,
    /// Removed workspaces still recoverable from gc (`wsp ls --removed`).
    Removed,
}

/// A listing of workspaces (`wsp ls`, `wsp ls --removed`).
#[derive(Serialize, JsonSchema)]
pub struct WorkspaceListOutput {
    /// Advice for the reader, such as how many removed workspaces are
    /// recoverable. Absent when there is nothing to say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Which set this listing covers.
    ///
    /// Lives here rather than on each entry because a listing is homogeneous --
    /// `wsp ls` lists active workspaces, `wsp ls --removed` lists removed ones.
    /// An entry read on its own is still unambiguous: `removed_at` is set if and
    /// only if the workspace was removed.
    pub state: ListState,
    /// The workspaces in the listing.
    pub workspaces: Vec<WorkspaceListEntry>,
}

/// One workspace in a `wsp ls` listing.
#[derive(Serialize, JsonSchema)]
pub struct WorkspaceListEntry {
    /// Workspace name.
    pub name: String,
    /// The branch every repo in the workspace shares.
    pub branch: String,
    /// How many repos the workspace holds.
    pub repo_count: usize,
    // Free to include: producing `repo_count` already enumerates them, and it
    // is the detail `wsp recover show` existed to provide.
    /// Identities of the repos in the workspace.
    #[serde(default)]
    pub repos: Vec<String>,
    /// Where the workspace is now: its normal path when active, its location
    /// under the gc directory when removed.
    pub path: String,
    /// When the workspace was removed. Set if and only if it was -- this is
    /// what distinguishes a removed entry from an active one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<String>,
    /// When gc will permanently delete a removed workspace. Absent for active
    /// workspaces.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Free-text description set with `wsp describe`. Absent when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// When the workspace was created, as RFC 3339.
    ///
    /// Empty when unknown: removed workspaces do not keep one, and an entry
    /// whose metadata will not parse has none to read. Omitted rather than
    /// serialized as `""`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub created: String,
    /// Disk usage of the workspace, present only when `--size` asked for it.
    /// Measuring means walking every file, so it is absent by default rather
    /// than zero: absent means "not measured", not "empty".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// When the workspace was last used, as RFC 3339. Absent when not
    /// recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<String>,
    /// Name of the template or workspace this one was created from. Absent
    /// when not recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_from: Option<String>,
}

/// The state of every repo in one workspace (`wsp st`).
#[derive(Serialize, JsonSchema)]
pub struct StatusOutput {
    /// Workspace name.
    pub workspace: String,
    /// The workspace branch.
    pub branch: String,
    /// Absolute path of the workspace directory.
    pub workspace_dir: PathBuf,
    /// Present when this result was produced without normal host state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    /// Free-text description set with `wsp describe`. Absent when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// When the workspace was created.
    pub created: DateTime<Utc>,
    /// One entry per repo in the workspace.
    pub repos: Vec<RepoStatusEntry>,
    /// Files and directories at the workspace root that wsp does not manage.
    /// Omitted when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub root: Vec<String>,
    #[serde(skip)]
    pub verbose: bool,
    /// Whether PR fetching is enabled in config. Controls PR column visibility.
    #[serde(skip)]
    pub pr_enabled: bool,
}

/// PR state fetched from the hosting forge (GitHub via `gh`).
/// Only populated when `pr = true` is set in config.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PrInfo {
    /// The PR number on the forge.
    pub number: u64,
    /// Web URL of the PR.
    pub url: String,
    /// "OPEN", "MERGED", or "CLOSED"
    pub state: String,
    /// The PR title.
    pub title: String,
    /// True for a draft PR. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_draft: bool,
}

/// The state of one repo in a workspace.
#[derive(Serialize, JsonSchema)]
pub struct RepoStatusEntry {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Shortest unique suffix of `identity`.
    pub shortname: String,
    /// Absolute path of the clone.
    pub path: String,
    /// The branch the clone's HEAD is on.
    pub branch: String,
    /// Commits on `branch` not yet on its upstream (or on the default branch
    /// when there is no upstream).
    pub ahead: u32,
    /// Commits on the upstream not yet on `branch`.
    pub behind: u32,
    /// Number of changed files in the working tree and index.
    pub changed: u32,
    /// Whether `branch` has an upstream to compare against.
    pub has_upstream: bool,
    /// How the repo takes part in the workspace. Currently always `active`.
    pub role: String,
    /// The changed files, as `git status --short` lines. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Why the repo's state could not be read. Absent on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Set when an active repo's HEAD is on a different branch than the workspace branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_branch: Option<String>,
    /// PR for the workspace branch on this repo's forge. Only set when `pr = true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrInfo>,
}

/// The diffs of every repo in one workspace (`wsp diff`).
#[derive(Serialize, JsonSchema)]
pub struct DiffOutput {
    /// Workspace name.
    pub workspace: String,
    /// The workspace branch.
    pub branch: String,
    /// Absolute path of the workspace directory.
    pub workspace_dir: PathBuf,
    /// Present when this result was produced without normal host state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    /// One entry per repo in the workspace.
    pub repos: Vec<RepoDiffEntry>,
}

/// One repo's diff.
#[derive(Serialize, JsonSchema)]
pub struct RepoDiffEntry {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Shortest unique suffix of `identity`.
    pub shortname: String,
    /// Absolute path of the clone.
    pub path: String,
    /// Unified diff text from git. Empty when the repo has no changes.
    pub diff: String,
    /// Why the diff could not be produced. Absent on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The commits on the workspace branch of every repo (`wsp log`).
#[derive(Serialize, JsonSchema)]
pub struct LogOutput {
    /// Workspace name.
    pub workspace: String,
    /// The workspace branch.
    pub branch: String,
    /// Absolute path of the workspace directory.
    pub workspace_dir: PathBuf,
    /// Present when this result was produced without normal host state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    #[serde(skip)]
    pub oneline: bool,
    /// One entry per repo in the workspace.
    pub repos: Vec<RepoLogEntry>,
}

/// One repo's commits.
#[derive(Serialize, JsonSchema)]
pub struct RepoLogEntry {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Shortest unique suffix of `identity`.
    pub shortname: String,
    /// Absolute path of the clone.
    pub path: String,
    /// Commits from git log, newest first. Empty in pass-through mode, where
    /// `raw` holds git's output instead.
    pub commits: Vec<LogCommit>,
    /// Git's own output, present when extra git log arguments were passed
    /// through. `commits` is then empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// Why the log could not be read. Absent on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One commit.
#[derive(Serialize, JsonSchema, Clone)]
pub struct LogCommit {
    /// Full commit hash.
    pub hash: String,
    /// Author date, as RFC 3339.
    pub authored_at: String,
    /// Unix timestamp — used by renderers for relative time, skipped in JSON.
    #[serde(skip)]
    pub timestamp: i64,
    /// First line of the commit message.
    pub subject: String,
}

/// Every config setting and its value (`wsp config ls`).
#[derive(Serialize, JsonSchema)]
pub struct ConfigListOutput {
    /// One entry per setting.
    #[serde(rename = "settings")]
    pub entries: Vec<ConfigListEntry>,
}

/// One config setting.
#[derive(Serialize, JsonSchema)]
pub struct ConfigListEntry {
    /// Config key, as passed to `wsp config get`.
    pub key: String,
    /// The effective value, rendered as a string.
    pub value: String,
    /// `workspace` when the workspace's own config sets the value. Absent
    /// otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// True when the setting is experimental and may change. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub experimental: bool,
}

/// One config value (`wsp config get`, `wsp template config get`).
#[derive(Serialize, JsonSchema)]
pub struct ConfigGetOutput {
    /// The key that was read.
    pub key: String,
    /// The value, or null when the key is unset.
    pub value: Option<String>,
}

/// The repos in one workspace (`wsp repo ls`).
#[derive(Serialize, JsonSchema)]
pub struct WorkspaceRepoListOutput {
    /// Workspace name.
    pub workspace: String,
    /// The workspace branch.
    pub branch: String,
    /// Absolute path of the workspace directory.
    pub workspace_dir: PathBuf,
    /// Present when this result was produced without normal host state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    /// One entry per repo in the workspace.
    pub repos: Vec<WorkspaceRepoListEntry>,
}

/// One repo in a workspace.
#[derive(Serialize, JsonSchema)]
pub struct WorkspaceRepoListEntry {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Shortest unique suffix of `identity`.
    pub shortname: String,
    /// The clone's directory name under the workspace root.
    pub dir_name: String,
}

/// The result of running one command in every repo (`wsp exec`).
#[derive(Serialize, JsonSchema)]
pub struct ExecOutput {
    /// Workspace name.
    pub workspace: String,
    /// One entry per repo the command ran in.
    pub repos: Vec<ExecRepoResult>,
}

/// The result of the command in one repo.
#[derive(Serialize, JsonSchema)]
pub struct ExecRepoResult {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Shortest unique suffix of `identity`.
    pub shortname: String,
    /// Absolute path of the clone.
    pub path: String,
    /// The clone's directory name under the workspace root.
    pub directory: String,
    /// The code the process exited with, or `-1` if it never chose one -- a
    /// signal killed it, or it could not be run at all. `signal` and `error`
    /// say which.
    ///
    /// Preferable to the shell's `128 + signal`, which cannot be told apart
    /// from a process that genuinely called `exit(141)`. On unix `-1` cannot
    /// collide at all, since exit codes there are 0-255. On Windows they are
    /// 32-bit and `exit(-1)` does yield `-1`, but `signal` is never set there,
    /// so the two cases mean the same thing: no signal, and that is the code.
    pub exit_code: i32,
    /// The signal that killed the process, absent if it exited normally.
    ///
    /// The reason `exit_code` can be `-1` without being ambiguous. Unix only:
    /// Windows has no signals, so this is never set there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// True when the command exited with code 0.
    pub ok: bool,
    /// The command's captured stdout. Absent when it was not captured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    /// The command's captured stderr. Absent when it was not captured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// Why the command could not be run. Absent when it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// How this invocation found the machine's wsp state. Present on outputs
/// produced without normal host state.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct InvocationContextOutput {
    /// Absolute path of the workspace the command ran against.
    pub workspace: String,
    /// `host` with normal global state, or `workspace_local` when only the
    /// workspace's own metadata was usable.
    pub mode: String,
    /// Whether the global data directory could be used.
    pub global_state: crate::config::Availability,
    /// Why global state is not available. Absent when it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_reason: Option<String>,
}

#[cfg(feature = "codegen")]
impl InvocationContextOutput {
    fn workspace_local_sample() -> Self {
        Self {
            workspace: "/home/user/dev/workspaces/my-feature".into(),
            mode: "workspace_local".into(),
            global_state: crate::config::Availability::Unavailable,
            global_reason: Some("global data directory is inaccessible".into()),
        }
    }
}

/// The result of fetching every repo in a workspace (`wsp repo fetch`).
#[derive(Serialize, JsonSchema)]
pub struct FetchOutput {
    /// Workspace name.
    pub workspace: String,
    /// Present when this result was produced without normal host state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    /// One entry per repo fetched.
    pub repos: Vec<FetchRepoResult>,
}

/// The result of fetching one repo.
#[derive(Serialize, JsonSchema)]
pub struct FetchRepoResult {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Shortest unique suffix of `identity`.
    pub shortname: String,
    /// True when the fetch succeeded.
    pub ok: bool,
    /// How the repo was fetched: `mirror` through the shared mirror, `direct`
    /// from the clone's own origin, or `none` when nothing was fetched.
    pub transport: String,
    /// Why the direct transport was used instead of the mirror. Absent when
    /// the mirror was used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// Why the fetch failed. Absent on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The result of a command that changes state, such as `wsp new`,
/// `wsp rename`, `wsp repo add` or `wsp config set`.
#[derive(Serialize, JsonSchema)]
pub struct MutationOutput {
    /// True when the change was made.
    pub ok: bool,
    /// What was done, in a sentence for people.
    pub message: String,
    /// How long the command took, in milliseconds. Absent for commands that
    /// do not time themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Advice on what to do next. Absent when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Name of the workspace the command created or changed. Absent for
    /// commands that are not about one workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Absolute path of that workspace. Present together with `workspace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Branch of that workspace. Present together with `workspace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Identifies a workspace-local mutation, whose global side effects were
    /// intentionally unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    /// Per-repo stages of a `wsp repo add`. Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<RepoAddResult>,
}

/// Independent stages let callers distinguish a published clone from membership
/// or guidance failures, and safely retry a partially completed add.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RepoAddResult {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Absolute path of the clone. Empty when no clone was published.
    pub path: String,
    /// Outcome of the clone stage, as a snake_case word. `not_attempted` when
    /// the add stopped before it.
    pub clone: String,
    /// Outcome of recording the repo in `.wsp.yaml`, as a snake_case word.
    /// `not_attempted` when the add stopped before it.
    pub membership: String,
    /// Outcome of updating agent guidance files, as a snake_case word.
    /// `not_attempted` when the add stopped before it.
    pub guidance: String,
    /// Whether setup commands ran (`ran`) or not (`skipped`).
    pub setup: String,
    /// Why `setup` has its value, as a snake_case word or an error message.
    pub setup_reason: String,
    /// Outcome of importing template settings, as a snake_case word.
    pub template_import: String,
    /// How the clone was obtained, such as `mirror`, or `none` when it was not.
    pub transport: String,
    /// Why the add failed. Absent on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RepoAddResult {
    pub fn pending(identity: &str) -> Self {
        Self {
            identity: identity.into(),
            path: String::new(),
            clone: "not_attempted".into(),
            membership: "not_attempted".into(),
            guidance: "not_attempted".into(),
            setup: "skipped".into(),
            setup_reason: "operation_not_completed".into(),
            template_import: "skipped".into(),
            transport: "none".into(),
            error: None,
        }
    }
}

/// Results from one `wsp rm` invocation.
///
/// The shape is the same for one workspace and a batch. Each item records the
/// outcome of one attempted removal; later workspace names are absent when an
/// earlier one fails.
#[derive(Serialize, JsonSchema)]
pub struct WorkspaceRemoveOutput {
    /// One entry per workspace attempted, in the order given.
    pub removals: Vec<WorkspaceRemoveResult>,
}

/// The outcome of removing one workspace.
#[derive(Serialize, JsonSchema)]
pub struct WorkspaceRemoveResult {
    /// Workspace name.
    pub workspace: String,
    /// True when the workspace was removed.
    pub ok: bool,
    /// What was done, in a sentence for people. Absent on failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Advice on what to do next, such as how to recover. Absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Why the removal failed. Absent on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl MutationOutput {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
            duration_ms: None,
            hint: None,
            workspace: None,
            path: None,
            branch: None,
            context: None,
            repos: Vec::new(),
        }
    }

    pub fn with_duration(mut self, duration_ms: u64) -> Self {
        self.duration_ms = Some(duration_ms);
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_workspace(
        mut self,
        name: impl Into<String>,
        path: impl Into<String>,
        branch: impl Into<String>,
    ) -> Self {
        self.workspace = Some(name.into());
        self.path = Some(path.into());
        self.branch = Some(branch.into());
        self
    }
}

/// A filesystem path (`wsp cd`).
#[derive(Serialize, JsonSchema)]
pub struct PathOutput {
    /// Absolute path of the destination directory.
    pub path: String,
}

/// The shape of every failure under `--json`, usage errors included.
#[derive(Serialize, JsonSchema)]
pub struct ErrorOutput {
    /// What went wrong, in a sentence for people.
    pub error: String,
}

/// The result of registering many repos at once (`wsp registry add --from`).
#[derive(Serialize, JsonSchema)]
pub struct ImportOutput {
    /// Identities of the repos that were registered.
    pub registered: Vec<String>,
    /// Repos that were skipped because they were already registered. Omitted
    /// when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// Repos that could not be registered. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<ImportFailure>,
}

/// One repo that could not be registered.
#[derive(Serialize, JsonSchema)]
pub struct ImportFailure {
    /// The repo that failed.
    pub name: String,
    /// Why it failed.
    pub error: String,
}

/// The result of following a repo to its new address (`wsp registry mv`).
#[derive(Serialize, JsonSchema)]
pub struct RegistryMoveOutput {
    /// Identity the repo was registered under before.
    pub from: String,
    /// Identity the repo is registered under now.
    pub to: String,
    /// URL the repo is registered with now.
    pub url: String,
    /// Workspaces whose clone and metadata now use the new address.
    pub workspaces: Vec<String>,
    /// Templates that now list the new address.
    pub templates: Vec<String>,
    /// Workspaces and templates that still use the old address. The registry
    /// has moved regardless. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<RegistryMoveFailure>,
}

/// One workspace or template that could not follow a moved repo.
#[derive(Serialize, JsonSchema)]
pub struct RegistryMoveFailure {
    /// `workspace` or `template`.
    pub kind: String,
    /// Name of the workspace or template.
    pub name: String,
    /// Why it still uses the old address.
    pub error: String,
}

/// The result of syncing every repo in a workspace with its upstream
/// (`wsp sync`).
#[derive(Serialize, JsonSchema)]
pub struct SyncOutput {
    /// Workspace name.
    pub workspace: String,
    /// The workspace branch.
    pub branch: String,
    /// True when `--dry-run` reported what would happen without changing
    /// anything.
    pub dry_run: bool,
    /// Present when this result was produced without normal host state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    /// One entry per repo in the workspace.
    pub repos: Vec<SyncRepoResult>,
}

/// Status of a single repo sync operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SyncRepoStatus {
    /// The sync completed successfully.
    Ok,
    /// The sync is paused mid-rebase/merge and resumes on the next sync.
    Paused,
    /// A hard error occurred (network failure, missing branch, etc.).
    Failed,
}

impl SyncRepoStatus {
    fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }
}

pub struct SyncRepoResult {
    pub identity: String,
    pub shortname: String,
    pub path: String,
    pub action: String,
    pub status: SyncRepoStatus,
    pub detail: Option<String>,
    pub error: Option<String>,
    pub transport: String,
    pub fallback_reason: Option<String>,
    /// Absolute path to repo dir — used by renderer for conflict footer.
    pub repo_dir: PathBuf,
    /// The git target ref (e.g. "origin/main") — used in conflict footer.
    pub target: String,
    /// The strategy used (e.g. "rebase", "merge") — used in conflict footer.
    pub strategy: String,
}

// The JSON form of `SyncRepoResult`: it leaves out the renderer-only fields
// and derives `ok` from `status`. `SyncRepoResult`'s schema is this one, so
// the two cannot describe different shapes.
/// The result of syncing one repo.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "SyncRepoResult")]
struct SyncRepoResultJson<'a> {
    /// Canonical `host/owner/repo` name.
    identity: &'a str,
    /// Shortest unique suffix of `identity`.
    shortname: &'a str,
    /// Absolute path of the clone.
    path: &'a str,
    /// What sync did or would do to the repo, in words for people, such as
    /// `rebase onto origin/main`.
    action: &'a str,
    /// Whether the repo synced, paused on a conflict, or failed.
    status: &'a SyncRepoStatus,
    /// True when `status` is `ok`.
    ok: bool,
    /// More about the outcome, such as what a resumed rebase or merge did.
    /// Absent when there is nothing to add.
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
    /// Why the sync failed. Absent unless `status` is `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    /// How the repo was fetched: `mirror`, `direct`, or `none`.
    transport: &'a str,
    /// Why the direct transport was used instead of the mirror. Absent when
    /// the mirror was used.
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_reason: Option<&'a str>,
}

impl serde::Serialize for SyncRepoResult {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        SyncRepoResultJson {
            identity: &self.identity,
            shortname: &self.shortname,
            path: &self.path,
            action: &self.action,
            status: &self.status,
            ok: self.status.is_ok(),
            detail: self.detail.as_deref(),
            error: self.error.as_deref(),
            transport: &self.transport,
            fallback_reason: self.fallback_reason.as_deref(),
        }
        .serialize(ser)
    }
}

impl JsonSchema for SyncRepoResult {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        SyncRepoResultJson::<'static>::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        SyncRepoResultJson::<'static>::schema_id()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        SyncRepoResultJson::<'static>::json_schema(generator)
    }
}

/// The result of abandoning a paused sync (`wsp sync --abort`).
#[derive(Serialize, JsonSchema)]
pub struct SyncAbortOutput {
    /// Workspace name.
    pub workspace: String,
    /// One entry per repo in the workspace.
    pub repos: Vec<SyncAbortRepoResult>,
}

/// The result of aborting the sync of one repo.
#[derive(Serialize, JsonSchema)]
pub struct SyncAbortRepoResult {
    /// Canonical `host/owner/repo` name.
    pub identity: String,
    /// Shortest unique suffix of `identity`.
    pub shortname: String,
    /// Absolute path of the clone.
    pub path: String,
    /// What was done to the repo, in words for people.
    pub action: String,
    /// True when the repo is no longer mid-rebase or mid-merge.
    pub ok: bool,
    /// Why the abort failed. Absent on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Doctor output types (moved from cli/doctor.rs so Output enum can reference them)
// ---------------------------------------------------------------------------

/// The result of checking wsp's invariants (`wsp doctor`).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct DoctorOutput {
    /// True when no check reported an error.
    pub ok: bool,
    /// Present when this result was produced without normal host state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InvocationContextOutput>,
    /// Every check that ran.
    pub checks: Vec<DoctorCheck>,
    /// Counts of the checks by status.
    pub summary: DoctorSummary,
}

/// One check and its result.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct DoctorCheck {
    /// What was checked: `global`, or `workspace/<name>` and
    /// `workspace/<name>/<repo>` for a workspace or one of its repos.
    pub scope: String,
    /// The check's kebab-case name, such as `config-parseable`.
    pub check: String,
    /// The check's result.
    pub status: CheckStatus,
    /// What the check found, in a sentence for people.
    pub message: String,
    /// True when `wsp doctor --fix` can repair the problem. Omitted when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fixable: bool,
    /// Check-specific structured data, such as expected and actual values.
    /// Absent when the check has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// The result of one doctor check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// Nothing wrong.
    Ok,
    /// Worth attention, but nothing is broken.
    Warn,
    /// Something is broken.
    Error,
}

/// Counts of doctor checks by status.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct DoctorSummary {
    /// How many checks ran.
    pub total: usize,
    /// How many passed.
    pub ok: usize,
    /// How many warned.
    pub warn: usize,
    /// How many found an error.
    pub error: usize,
    /// How many problems `--fix` repaired.
    pub fixed: usize,
}

// ---------------------------------------------------------------------------
// Sample constructors for SKILL.md generation (codegen only)
// ---------------------------------------------------------------------------

#[cfg(feature = "codegen")]
impl RepoListOutput {
    pub fn sample() -> Self {
        Self {
            repos: vec![RepoListEntry {
                identity: "github.com/acme/api-gateway".into(),
                shortname: "api-gateway".into(),
                url: "git@github.com:acme/api-gateway.git".into(),
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl TemplateListOutput {
    pub fn sample() -> Self {
        Self {
            templates: vec![TemplateListEntry {
                name: "backend".into(),
                repo_count: 3,
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl TemplateShowOutput {
    pub fn sample() -> Self {
        Self {
            name: "backend".into(),
            repos: vec![
                TemplateShowRepo {
                    url: "git@github.com:acme/api-gateway.git".into(),
                    identity: "github.com/acme/api-gateway".into(),
                },
                TemplateShowRepo {
                    url: "git@github.com:acme/user-service.git".into(),
                    identity: "github.com/acme/user-service".into(),
                },
            ],
        }
    }
}

#[cfg(feature = "codegen")]
impl WorkspaceListOutput {
    pub fn sample() -> Self {
        Self {
            hint: Some("1 removed workspace recoverable (wsp ls --removed)".into()),
            state: ListState::Active,
            workspaces: vec![WorkspaceListEntry {
                name: "my-feature".into(),
                branch: "my-feature".into(),
                repo_count: 2,
                repos: vec![
                    "github.com/acme/api-gateway".into(),
                    "github.com/acme/user-service".into(),
                ],
                path: "/home/user/dev/workspaces/my-feature".into(),
                removed_at: None,
                expires_at: None,
                description: Some("migrating billing to stripe v3".into()),
                created: "2026-03-01T10:00:00+00:00".into(),
                size_bytes: None,
                last_used: Some("2026-03-06T15:30:00+00:00".into()),
                created_from: Some("backend".into()),
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl WorkspaceListOutput {
    /// The `--removed --size` listing. A separate sample because `state`,
    /// `removed_at`, `expires_at` and `size_bytes` are all absent from the
    /// active one, and an agent cannot guess a shape it has never seen.
    pub fn sample_removed() -> Self {
        Self {
            hint: None,
            state: ListState::Removed,
            workspaces: vec![WorkspaceListEntry {
                name: "old-feature".into(),
                branch: "old-feature".into(),
                repo_count: 1,
                repos: vec!["github.com/acme/api-gateway".into()],
                path: "/home/user/.local/share/wsp/gc/old-feature__20260301T100000.000".into(),
                size_bytes: Some(41_943_040),
                removed_at: Some("2026-03-01T10:00:00+00:00".into()),
                expires_at: Some("2026-03-08T10:00:00+00:00".into()),
                description: None,
                created: String::new(),
                last_used: None,
                created_from: None,
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl StatusOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            branch: "my-feature".into(),
            description: Some("migrating billing to stripe v3".into()),
            workspace_dir: PathBuf::from("/home/user/dev/workspaces/my-feature"),
            context: Some(InvocationContextOutput::workspace_local_sample()),
            created: "2026-01-15T10:00:00Z".parse::<DateTime<Utc>>().unwrap(),
            repos: vec![RepoStatusEntry {
                identity: "github.com/acme/api-gateway".into(),
                shortname: "api-gateway".into(),
                path: "/home/user/dev/workspaces/my-feature/api-gateway".into(),
                branch: "my-feature".into(),
                ahead: 2,
                behind: 0,
                changed: 1,
                has_upstream: true,
                role: "active".into(),
                files: vec!["M src/billing.rs".into(), "?? src/stripe/".into()],
                error: None,
                expected_branch: Some("my-feature".into()),
                pr: Some(PrInfo {
                    number: 412,
                    title: "Migrate billing to stripe v3".into(),
                    state: "open".into(),
                    is_draft: true,
                    url: "https://github.com/acme/api-gateway/pull/412".into(),
                }),
            }],
            root: vec!["AGENTS.md".into()],
            verbose: true,
            pr_enabled: true,
        }
    }
}

#[cfg(feature = "codegen")]
impl DiffOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            branch: "my-feature".into(),
            workspace_dir: PathBuf::from("/home/user/dev/workspaces/my-feature"),
            context: Some(InvocationContextOutput::workspace_local_sample()),
            repos: vec![RepoDiffEntry {
                identity: "github.com/acme/api-gateway".into(),
                shortname: "api-gateway".into(),
                path: "/home/user/dev/workspaces/my-feature/api-gateway".into(),
                diff: "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,4 @@\n+use std::io;\n ..."
                    .into(),
                error: None,
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl LogOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            branch: "my-feature".into(),
            workspace_dir: PathBuf::from("/home/user/dev/workspaces/my-feature"),
            context: Some(InvocationContextOutput::workspace_local_sample()),
            oneline: false,
            repos: vec![RepoLogEntry {
                identity: "github.com/acme/api-gateway".into(),
                shortname: "api-gateway".into(),
                path: "/home/user/dev/workspaces/my-feature/api-gateway".into(),
                commits: vec![LogCommit {
                    hash: "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".into(),
                    authored_at: "2023-11-14T22:13:20+00:00".into(),
                    timestamp: 1700000000,
                    subject: "feat: add billing endpoint".into(),
                }],
                raw: Some("a1b2c3d feat: add billing endpoint\n".into()),
                error: None,
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl SyncOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            branch: "my-feature".into(),
            dry_run: false,
            context: Some(InvocationContextOutput {
                workspace: "/home/user/dev/workspaces/my-feature".into(),
                mode: "workspace_local".into(),
                global_state: crate::config::Availability::Unavailable,
                global_reason: Some("global data directory is inaccessible".into()),
            }),
            repos: vec![SyncRepoResult {
                identity: "github.com/acme/api-gateway".into(),
                shortname: "api-gateway".into(),
                path: "/home/user/dev/workspaces/my-feature/api-gateway".into(),
                action: "rebase onto origin/main".into(),
                status: SyncRepoStatus::Ok,
                detail: Some("2 commit(s) rebased".into()),
                error: None,
                transport: "direct".into(),
                fallback_reason: Some("global data directory is inaccessible".into()),
                repo_dir: PathBuf::from("/tmp"),
                target: String::new(),
                strategy: String::new(),
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl SyncAbortOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            repos: vec![
                SyncAbortRepoResult {
                    identity: "github.com/acme/api-gateway".into(),
                    shortname: "api-gateway".into(),
                    path: "/home/user/dev/workspaces/my-feature/api-gateway".into(),
                    action: "skip".into(),
                    ok: true,
                    error: None,
                },
                SyncAbortRepoResult {
                    identity: "github.com/acme/user-service".into(),
                    shortname: "user-service".into(),
                    path: "/home/user/dev/workspaces/my-feature/user-service".into(),
                    action: "rebase aborted".into(),
                    ok: true,
                    error: None,
                },
            ],
        }
    }
}

#[cfg(feature = "codegen")]
impl ConfigListOutput {
    pub fn sample() -> Self {
        Self {
            entries: vec![
                ConfigListEntry {
                    key: "branch-prefix".into(),
                    value: "jg".into(),
                    source: None,
                    experimental: false,
                },
                ConfigListEntry {
                    key: "workspaces-dir".into(),
                    value: "~/dev/workspaces".into(),
                    source: None,
                    experimental: false,
                },
                ConfigListEntry {
                    key: "sync-strategy".into(),
                    value: "rebase".into(),
                    source: Some("workspace".into()),
                    experimental: true,
                },
            ],
        }
    }
}

#[cfg(feature = "codegen")]
impl ConfigGetOutput {
    pub fn sample() -> Self {
        Self {
            key: "branch-prefix".into(),
            value: Some("jg".into()),
        }
    }
}

#[cfg(feature = "codegen")]
impl WorkspaceRepoListOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            branch: "my-feature".into(),
            workspace_dir: PathBuf::from("/home/user/dev/workspaces/my-feature"),
            context: Some(InvocationContextOutput::workspace_local_sample()),
            repos: vec![
                WorkspaceRepoListEntry {
                    identity: "github.com/acme/api-gateway".into(),
                    shortname: "api-gateway".into(),
                    dir_name: "api-gateway".into(),
                },
                WorkspaceRepoListEntry {
                    identity: "github.com/acme/shared-lib".into(),
                    shortname: "shared-lib".into(),
                    dir_name: "shared-lib".into(),
                },
            ],
        }
    }
}

#[cfg(feature = "codegen")]
impl ExecOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            repos: vec![
                ExecRepoResult {
                    identity: "github.com/acme/api-gateway".into(),
                    shortname: "api-gateway".into(),
                    path: "/home/user/dev/workspaces/my-feature/api-gateway".into(),
                    directory: "api-gateway".into(),
                    exit_code: 0,
                    signal: None,
                    ok: true,
                    stdout: Some("hello\n".into()),
                    stderr: Some(String::new()),
                    error: None,
                },
                // A second repo that was signalled, so the generated docs show
                // `signal` at all. It is omitted when absent, so a sample with
                // only a successful repo would never mention it and an agent
                // would have no way to learn it exists.
                ExecRepoResult {
                    identity: "github.com/acme/user-service".into(),
                    shortname: "user-service".into(),
                    path: "/home/user/dev/workspaces/my-feature/user-service".into(),
                    directory: "user-service".into(),
                    exit_code: -1,
                    signal: Some(15),
                    ok: false,
                    stdout: Some(String::new()),
                    stderr: None,
                    error: None,
                },
            ],
        }
    }
}

#[cfg(feature = "codegen")]
impl FetchOutput {
    pub fn sample() -> Self {
        Self {
            workspace: "my-feature".into(),
            context: Some(InvocationContextOutput {
                workspace: "/home/user/dev/workspaces/my-feature".into(),
                mode: "workspace_local".into(),
                global_state: crate::config::Availability::Unavailable,
                global_reason: Some("global data directory is inaccessible".into()),
            }),
            repos: vec![FetchRepoResult {
                identity: "github.com/acme/api-gateway".into(),
                shortname: "api-gateway".into(),
                ok: true,
                transport: "direct".into(),
                fallback_reason: Some("mirror_store_unavailable".into()),
                error: None,
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl MutationOutput {
    /// The `wsp new` shape, which is the one that carries every field: the
    /// workspace triple and a hint. A sample of a bare mutation would leave
    /// four fields undocumented.
    pub fn sample() -> Self {
        Self {
            ok: false,
            message: "Repo add partially completed; inspect per-repository outcomes and retry."
                .into(),
            duration_ms: Some(1_284),
            hint: Some("run `wsp cd my-feature` to enter it".into()),
            workspace: Some("my-feature".into()),
            path: Some("/home/user/dev/workspaces/my-feature".into()),
            branch: Some("my-feature".into()),
            context: Some(InvocationContextOutput::workspace_local_sample()),
            repos: vec![RepoAddResult {
                identity: "github.com/acme/api".into(),
                path: "/home/user/dev/workspaces/my-feature/api".into(),
                clone: "created".into(),
                membership: "updated".into(),
                guidance: "failed".into(),
                setup: "skipped".into(),
                setup_reason: "workspace_local_policy".into(),
                template_import: "skipped".into(),
                transport: "direct".into(),
                error: Some("example: generated guidance could not be written".into()),
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl WorkspaceRemoveOutput {
    pub fn sample() -> Self {
        Self {
            removals: vec![
                WorkspaceRemoveResult {
                    workspace: "my-feature".into(),
                    ok: true,
                    message: Some("Workspace \"my-feature\" removed.".into()),
                    hint: Some(
                        "recoverable until 2026-01-08 — `wsp recover my-feature` restores it, \
                         `wsp ls --removed` lists all"
                            .into(),
                    ),
                    error: None,
                },
                WorkspaceRemoveResult {
                    workspace: "cleanup".into(),
                    ok: false,
                    message: None,
                    hint: None,
                    error: Some("workspace \"cleanup\" has unsaved work".into()),
                },
            ],
        }
    }
}

#[cfg(feature = "codegen")]
impl ErrorOutput {
    pub fn sample() -> Self {
        Self {
            error: "repo \"foo\" not found".into(),
        }
    }
}

#[cfg(feature = "codegen")]
impl ImportOutput {
    pub fn sample() -> Self {
        Self {
            registered: vec![
                "github.com/acme/api-gateway".into(),
                "github.com/acme/user-service".into(),
            ],
            skipped: vec!["github.com/acme/shared-lib".into()],
            failed: vec![ImportFailure {
                name: "github.com/acme/archived".into(),
                error: "repository is archived".into(),
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl RegistryMoveOutput {
    pub fn sample() -> Self {
        Self {
            from: "github.com/acme/api-gateway".into(),
            to: "github.com/acme-labs/api-gateway".into(),
            url: "git@github.com:acme-labs/api-gateway.git".into(),
            workspaces: vec!["add-billing".into()],
            templates: vec!["backend".into()],
            failed: vec![RegistryMoveFailure {
                kind: "workspace".into(),
                name: "old-spike".into(),
                error: "remote has no configured URL".into(),
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl SetupCommandsOutput {
    pub fn sample() -> Self {
        Self {
            repo: "github.com/acme/api-gateway".into(),
            commands: vec![SetupCommandEntry {
                command: "npm install".into(),
                source: "repo".into(),
            }],
        }
    }
}

#[cfg(feature = "codegen")]
impl DoctorOutput {
    pub fn sample() -> Self {
        Self {
            ok: false,
            context: Some(InvocationContextOutput::workspace_local_sample()),
            checks: vec![
                DoctorCheck {
                    scope: "global".into(),
                    check: "config-parseable".into(),
                    status: CheckStatus::Ok,
                    message: "config is valid (5 registered repos)".into(),
                    fixable: false,
                    details: None,
                },
                DoctorCheck {
                    scope: "workspace/my-feature/bar".into(),
                    check: "origin-url-match".into(),
                    status: CheckStatus::Warn,
                    message: "bar: origin URL differs from registered URL".into(),
                    fixable: true,
                    details: Some(serde_json::json!({
                        "clone_url": "git@github.com:acme/bar.git",
                        "registered_url": "https://github.com/acme/bar"
                    })),
                },
                DoctorCheck {
                    scope: "workspace/my-feature/foo".into(),
                    check: "identity-match".into(),
                    status: CheckStatus::Warn,
                    message: "foo: origin URL resolves to github.com/acme/foo-renamed but .wsp.yaml says github.com/acme/foo; run `wsp doctor --fix` to record github.com/acme/foo-renamed for this clone".into(),
                    fixable: true,
                    details: Some(serde_json::json!({
                        "clone_identity": "github.com/acme/foo-renamed",
                        "metadata_identity": "github.com/acme/foo"
                    })),
                },
            ],
            summary: DoctorSummary {
                total: 9,
                ok: 7,
                warn: 2,
                error: 0,
                fixed: 0,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Setup commands output
// ---------------------------------------------------------------------------

/// The setup commands that run for one repo (`wsp repo setup-commands ls`,
/// `wsp template setup-commands ls`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct SetupCommandsOutput {
    /// Canonical `host/owner/repo` name.
    pub repo: String,
    /// The commands, in the order they run.
    pub commands: Vec<SetupCommandEntry>,
}

/// One setup command.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SetupCommandEntry {
    /// The shell command line.
    pub command: String,
    /// Where the command is configured, such as `repo` or `template`.
    pub source: String,
}

// ---------------------------------------------------------------------------
// Output enum — returned by all command handlers
// ---------------------------------------------------------------------------

pub enum Output {
    RepoList(RepoListOutput),
    TemplateList(TemplateListOutput),
    TemplateShow(TemplateShowOutput),
    WorkspaceList(WorkspaceListOutput),
    /// Text-only `wsp ls --quiet` output. The flag rejects `--json`.
    WorkspaceNames(Vec<String>),
    WorkspaceRepoList(WorkspaceRepoListOutput),
    Status(StatusOutput),
    Diff(DiffOutput),
    Log(LogOutput),
    Exec(ExecOutput),
    Fetch(FetchOutput),
    Sync(SyncOutput),
    SyncAbort(SyncAbortOutput),
    ConfigList(ConfigListOutput),
    ConfigGet(ConfigGetOutput),
    Mutation(MutationOutput),
    WorkspaceRemove(WorkspaceRemoveOutput),
    Import(ImportOutput),
    RegistryMove(RegistryMoveOutput),
    Path(PathOutput),
    Doctor(DoctorOutput),
    SetupCommands(SetupCommandsOutput),
    None,
}
