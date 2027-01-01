use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::filelock::FileLock;
use crate::progress;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchSafety {
    Merged,
    SquashMerged,
    PushedToRemote,
    Unmerged,
}

fn path_str(p: &Path) -> Result<&str> {
    p.to_str().context("path contains non-UTF8 characters")
}

fn git_command() -> io::Result<Command> {
    let execution = crate::git_policy::execution();
    crate::git_process::command(
        std::ffi::OsStr::new("git"),
        execution.detached,
        execution.launcher.as_deref(),
    )
}

/// Validate that a string is a valid git branch name.
/// Uses `git check-ref-format` with the `--branch` flag so bare names
/// (without `refs/heads/` prefix) are accepted.
pub fn validate_branch_name(name: &str) -> Result<()> {
    let _progress = progress::Progress::start("Validating branch name");
    let output = inherited_output(git_command()?.args(["check-ref-format", "--branch", name]))?;
    if !output.status.success() {
        bail!("{:?} is not a valid git branch name", name);
    }
    Ok(())
}

/// Execute a git command and return trimmed stdout.
///
/// # Security
///
/// All arguments are passed directly to `git` via `std::process::Command` —
/// there is no shell involved. However, certain git subcommands can execute
/// arbitrary code (e.g. `config core.sshCommand`, `config core.hooksPath`,
/// `config diff.external`). **Callers must never pass untrusted input as
/// arguments.** All call sites in this library use only statically-known
/// argument strings or values that have been validated upstream.
pub fn run(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    run_with_env(dir, args, &[])
}

/// Execute a git command with additional environment variables.
///
/// # Security
///
/// See [`run`] — the same trust constraints apply. Additionally, `env` keys
/// and values are injected directly into the child process environment without
/// sanitization. Callers must not derive these from untrusted input.
pub(crate) fn run_with_env(
    dir: Option<&Path>,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<String> {
    run_command(dir, args, env, false)
}

/// Run a Git command against a caller-owned repository after discarding
/// inherited variables that could redirect that operation elsewhere.
///
/// This is intentionally reserved for workspace-local direct refreshes and
/// clone ownership validation. Ordinary Git operations retain the user's
/// configured Git environment, including `GIT_CONFIG_GLOBAL`.
pub fn run_sanitized(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    run_command(dir, args, &[], true)
}

fn run_command(
    dir: Option<&Path>,
    args: &[&str],
    env: &[(&str, &str)],
    sanitized: bool,
) -> Result<String> {
    let _progress = progress::Progress::start(operation_label(
        dir,
        args.first().copied().unwrap_or("command"),
    ));
    let mut cmd = git_command()?;
    cmd.args(args);
    if sanitized {
        sanitize_repository_environment(&mut cmd);
    }
    // Git status-like probes may otherwise refresh a clone's index merely by
    // observing it. Required locks still work; this disables only Git's
    // optional lock acquisition and keeps read-only wsp commands read-only.
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }

    let output = inherited_output(&mut cmd)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let args_str = args.join(" ");
        if let Some(d) = dir {
            bail!(
                "git {} (in {}): {}\n{}",
                args_str,
                d.display(),
                output.status,
                stderr
            );
        } else {
            bail!("git {}: {}\n{}", args_str, output.status, stderr);
        }
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Variables that make Git ignore the working directory and operate on a
/// repository the caller did not choose. Git sets several of them itself when
/// it runs a hook or an alias, so any child of such a process inherits them.
const GIT_DISCOVERY_VARS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_NAMESPACE",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
];

/// Remove the variables by which an inherited environment redirects Git away
/// from the directory a child process is started in.
///
/// For commands wsp starts inside a repository it picked (`wsp exec`, setup
/// commands): `current_dir` alone is not an ownership boundary, because Git
/// honours these variables ahead of it. Config and authentication variables
/// are left alone; they are the user's, not routing.
pub fn scrub_git_discovery_env(command: &mut Command) {
    for key in GIT_DISCOVERY_VARS {
        command.env_remove(key);
    }
}

/// Prevent an inherited Git invocation environment from redirecting an
/// operation away from the repository supplied by the caller.
///
/// wsp always chooses the repository path explicitly, so no product git
/// operation may inherit routing overrides or config injection.
/// Authentication variables remain intact.
fn sanitize_repository_environment(command: &mut Command) {
    scrub_git_discovery_env(command);
    for (key, _) in std::env::vars_os() {
        let key_text = key.to_string_lossy();
        if key_text == "GIT_CONFIG_PARAMETERS"
            || key_text == "GIT_CONFIG_COUNT"
            || key_text.starts_with("GIT_CONFIG_KEY_")
            || key_text.starts_with("GIT_CONFIG_VALUE_")
            || matches!(
                key_text.as_ref(),
                "GIT_CONFIG_GLOBAL"
                    | "GIT_CONFIG_SYSTEM"
                    | "GIT_CONFIG_NOSYSTEM"
                    | "GIT_TEMPLATE_DIR"
            )
        {
            command.env_remove(key);
        }
    }
}

/// Carry Git's transport settings into a private transport repository. URL
/// rewrites are part of Git's normal connection behavior, but remote settings
/// must not replace the URL and refspecs already selected by wsp. Flattening
/// includes also preserves includeIf rules scoped to the original clone.
fn preserve_transport_git_config(
    command: &mut Command,
    dir: Option<&Path>,
    allow_rewrites: bool,
) -> io::Result<()> {
    let _progress =
        progress::Progress::start(operation_label(dir, "reading transport configuration"));
    let mut entries = Vec::new();
    let mut reader = git_command()?;
    reader.args(["config", "--null", "--list", "--show-scope", "--includes"]);
    if let Some(dir) = dir {
        reader.current_dir(dir);
    }
    if let Ok(output) = inherited_output(&mut reader)
        && output.status.success()
    {
        let mut fields = output.stdout.split(|byte| *byte == 0);
        while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
            if scope != b"system"
                && scope != b"global"
                && scope != b"command"
                && !(scope == b"local" && entry.starts_with(b"url."))
            {
                continue;
            }
            let Some(split) = entry.iter().position(|byte| *byte == b'\n') else {
                continue;
            };
            let (key, value) = entry.split_at(split);
            let value = &value[1..];
            let (Ok(key), Ok(value)) = (std::str::from_utf8(key), std::str::from_utf8(value))
            else {
                continue;
            };
            if (!allow_rewrites && key.starts_with("url."))
                || key.starts_with("remote.")
                || key.starts_with("include.")
                || key.starts_with("includeif.")
            {
                continue;
            }
            entries.push((key.to_owned(), value.to_owned()));
        }
    }
    command.env("GIT_CONFIG_COUNT", entries.len().to_string());
    for (index, (key, value)) in entries.iter().enumerate() {
        command.env(format!("GIT_CONFIG_KEY_{index}"), key);
        command.env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    Ok(())
}

pub fn clone_bare(url: &str, dest: &Path) -> Result<()> {
    let dest_str = path_str(dest)?;
    run_with_progress(
        dest.parent(),
        &["clone", "--bare", "--progress", url, dest_str],
        "Cloning...",
        true,
    )?;
    Ok(())
}

/// Clone from the selected URL, allowing Git to rewrite its transport while
/// retaining the URL supplied to wsp in the clone's origin configuration.
pub fn clone_direct(url: &str, dest: &Path) -> Result<()> {
    let destination = path_str(dest)?;
    run_clean_git(
        dest.parent(),
        &["clone", "--no-local", "--progress", "--", url, destination],
    )?;
    Ok(())
}

pub fn configure_fetch_refspec(dir: &Path) -> Result<()> {
    // Clear any existing refspecs first (ignore error if none exist)
    let _ = run(Some(dir), &["config", "--unset-all", "remote.origin.fetch"]);
    // Keep refs/heads/* in sync so git clone --local gets a current checkout
    run(
        Some(dir),
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/heads/*",
        ],
    )?;
    // Also map upstream branches into refs/remotes/origin/* for workspace clones
    run(
        Some(dir),
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    )?;
    Ok(())
}

fn ensure_fetch_refspec(dir: &Path) -> Result<()> {
    let refspecs =
        run(Some(dir), &["config", "--get-all", "remote.origin.fetch"]).unwrap_or_default();
    // Reconfigure if missing entirely or missing the refs/heads→refs/heads mapping
    // (old mirrors only had +refs/heads/*:refs/remotes/origin/*)
    if !refspecs.contains("+refs/heads/*:refs/heads/*") {
        configure_fetch_refspec(dir)?;
    }
    Ok(())
}

/// Write a local git config key/value.
///
/// # Security
///
/// `key` and `value` are passed directly to `git config --local`. Git config
/// keys such as `core.sshCommand`, `core.hooksPath`, `core.pager`, and
/// `diff.external` can execute arbitrary commands on subsequent git operations.
/// **Callers must never derive `key` or `value` from untrusted input.**
pub(crate) fn set_config(dir: &Path, key: &str, value: &str) -> Result<()> {
    run(Some(dir), &["config", "--local", key, value])?;
    Ok(())
}

/// Read a local git config value. Returns Err if the key is not set.
pub fn get_config(dir: &Path, key: &str) -> Result<String> {
    run(Some(dir), &["config", "--local", key])
}

pub fn fetch(dir: &Path, prune: bool) -> Result<()> {
    ensure_fetch_refspec(dir)?;
    let origin = remote_get_configured_url(dir, "origin")?;
    fetch_at_url_with_refspecs(
        dir,
        &origin,
        &[
            "+refs/heads/*:refs/heads/*".into(),
            "+refs/heads/*:refs/remotes/origin/*".into(),
        ],
        &["refs/heads/", "refs/remotes/origin/", "refs/tags/"],
        prune,
        true,
        true,
    )
}

/// Fetch with an interactive activity indicator.
pub fn fetch_with_progress(dir: &Path, prune: bool) -> Result<()> {
    let display = progress::Progress::start("Fetching...");
    let result = fetch(dir, prune);
    display.finish();
    result
}

fn operation_label(dir: Option<&Path>, phase: &str) -> String {
    let name = dir.and_then(|path| {
        // A fetch stage is named after the repository whose Git directory
        // holds it: `app/.git/wsp-fetch-x` and `app.git/wsp-fetch-x` are `app`.
        let path = match path.file_name().zip(path.parent()) {
            Some((name, git_dir)) if name.to_string_lossy().starts_with(FETCH_STAGE_PREFIX) => {
                match git_dir.parent() {
                    Some(clone) if git_dir.file_name().is_some_and(|name| name == ".git") => clone,
                    _ => git_dir,
                }
            }
            _ => path,
        };
        path.file_name()
            .map(|name| name.to_string_lossy().trim_end_matches(".git").to_owned())
    });
    match name {
        Some(name) => format!("{name} · Git {phase}"),
        None => format!("Git {phase}"),
    }
}

fn clone_label(args: &[&str]) -> String {
    let source = args
        .get(args.len().saturating_sub(2))
        .copied()
        .unwrap_or("");
    let identity = crate::giturl::parse(source)
        .ok()
        .map(|url| crate::giturl::display_identity(&url.identity()))
        .unwrap_or_else(|| {
            Path::new(source)
                .file_name()
                .map(|name| name.to_string_lossy().trim_end_matches(".git").to_owned())
                .unwrap_or_else(|| "repository".into())
        });
    format!("Cloning {identity}")
}

fn run_with_progress(
    dir: Option<&Path>,
    args: &[&str],
    initial_progress: &str,
    allow_rewrites: bool,
) -> Result<()> {
    let label = if args.first() == Some(&"clone") {
        clone_label(args)
    } else {
        operation_label(dir, initial_progress.trim_end_matches('.'))
    };
    let display = progress::Progress::start(&label);
    let mut cmd = git_command()?;
    cmd.args(args);
    // Preserve clone's existing input contract: only the human TTY clone path
    // inherits stdin. Captured/non-terminal clones do not consume caller input.
    cmd.stdin(if io::stderr().is_terminal() {
        Stdio::inherit()
    } else {
        Stdio::null()
    });
    sanitize_repository_environment(&mut cmd);
    preserve_transport_git_config(&mut cmd, dir, allow_rewrites)?;
    cmd.env("GIT_CONFIG_NOSYSTEM", "1").env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    );
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    let output = capture_with_progress(
        &mut cmd,
        &display.reporter(),
        &label,
        None,
        !io::stderr().is_terminal(),
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let args_str = args.join(" ");
        if let Some(d) = dir {
            bail!(
                "git {} (in {}): {}\n{}",
                args_str,
                d.display(),
                output.status,
                stderr
            );
        }
        bail!("git {}: {}\n{}", args_str, output.status, stderr);
    }
    Ok(())
}

/// Capture required Git output under the invocation's terminal policy.
fn inherited_output(command: &mut Command) -> io::Result<std::process::Output> {
    let _display = progress::Progress::start("Running Git");
    capture_with_policy(
        command,
        None,
        "Running Git",
        None,
        true,
        crate::git_policy::execution(),
        None,
    )
    .map(|(output, _)| output)
    .map_err(io::Error::other)
}

/// Drain required output independently from optional terminal observation.
fn capture_with_progress(
    command: &mut Command,
    reporter: &progress::Reporter,
    label: &str,
    input: Option<&mut (dyn Read + Send)>,
    retain_stdout: bool,
) -> Result<std::process::Output> {
    capture_with_policy(
        command,
        Some(reporter),
        label,
        input,
        retain_stdout,
        crate::git_policy::execution(),
        None,
    )
    .map(|(output, _)| output)
}

fn capture_with_policy(
    command: &mut Command,
    reporter: Option<&progress::Reporter>,
    label: &str,
    input: Option<&mut (dyn Read + Send)>,
    retain_stdout: bool,
    execution: crate::git_policy::Execution,
    deadline: Option<Instant>,
) -> Result<(std::process::Output, bool)> {
    enum Packet {
        Stdout(io::Result<Vec<u8>>),
        Stderr(Vec<u8>),
        End(io::Result<()>),
        Input(io::Result<()>),
    }
    let _owner = crate::git_policy::native_terminal(&execution);
    let terminal = io::stderr().is_terminal();
    let transfer = command
        .get_args()
        .nth(if cfg!(unix) && execution.detached {
            2
        } else {
            0
        })
        .is_some_and(|arg| arg == "fetch" || arg == "clone");
    let interactive = !execution.detached && terminal && transfer && progress::human_terminal();
    let _terminal = if interactive {
        Some(progress::yield_terminal(label))
    } else if !execution.detached {
        Some(progress::suspend())
    } else {
        None
    };
    if execution.detached {
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("SSH_ASKPASS_REQUIRE", "never");
    }
    command
        .stdout(if retain_stdout {
            Stdio::piped()
        } else if interactive && progress::human_terminal() {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .stderr(if interactive {
            Stdio::inherit()
        } else {
            Stdio::piped()
        });
    if input.is_none() {
        command.stdin(if !execution.detached && terminal {
            Stdio::inherit()
        } else {
            Stdio::null()
        });
    }
    let child = crate::git_process::spawn(command, execution.detached)?;
    let stdin = if input.is_some() {
        child.take_stdin()
    } else {
        None
    };
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();
    let (sender, receiver) = std::sync::mpsc::sync_channel(16);
    let mut captured_stdout = Vec::new();
    let mut captured_stderr = Vec::new();
    let mut timed_out = false;
    let mut parser = reporter.map(|reporter| StderrProgress::new(reporter, label));
    let expected = if input.is_some() { 3 } else { 2 };
    let result: Result<()> = std::thread::scope(|scope| {
        if let Some(source) = input {
            let input_sender = sender.clone();
            let mut stdin = stdin.expect("piped stdin configured for required input");
            scope.spawn(move || {
                let result = io::copy(source, &mut stdin).map(|_| ());
                drop(stdin);
                let _ = input_sender.send(Packet::Input(result));
            });
        }
        let stdout_sender = sender.clone();
        scope.spawn(move || {
            let mut bytes = Vec::new();
            let result = if let Some(mut stdout) = stdout {
                stdout.read_to_end(&mut bytes).map(|_| bytes)
            } else {
                Ok(bytes)
            };
            let _ = stdout_sender.send(Packet::Stdout(result));
        });
        scope.spawn(move || {
            let result = (|| {
                let Some(mut stderr) = stderr else {
                    return Ok(());
                };
                let mut bytes = [0; 4096];
                loop {
                    let count = stderr.read(&mut bytes)?;
                    if count == 0 {
                        break;
                    }
                    if sender
                        .send(Packet::Stderr(bytes[..count].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(())
            })();
            let _ = sender.send(Packet::End(result));
        });
        let mut complete = 0;
        let mut error = None;
        while complete < expected || (deadline.is_some() && !child.has_exited()?) {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(Packet::Stdout(result)) => {
                    complete += 1;
                    match result {
                        Ok(bytes) => captured_stdout = bytes,
                        Err(e) => error = Some(e),
                    }
                }
                Ok(Packet::Stderr(bytes)) => {
                    if deadline.is_none() {
                        captured_stderr.extend_from_slice(&bytes);
                    } else {
                        let remaining = MAX_PROGRESS_RECORD.saturating_sub(captured_stderr.len());
                        captured_stderr.extend_from_slice(&bytes[..remaining.min(bytes.len())]);
                    }
                    if let Some(parser) = &mut parser {
                        parser.push(&bytes);
                    }
                }
                Ok(Packet::End(result) | Packet::Input(result)) => {
                    complete += 1;
                    if let Err(e) = result {
                        error = Some(e);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(parser) = &mut parser {
                        parser.flush_partial();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) if complete == expected => {
                    // Streams can close before the child exits. Keep its bounded
                    // deadline and cancellation active until exit is observed.
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    error = Some(io::Error::other("Git capture workers disconnected"));
                    break;
                }
            }
            if !timed_out && deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                timed_out = true;
                if let Err(failure) = child.kill_tree() {
                    error = Some(failure);
                }
            }
            if error.is_some() {
                // Required capture failure may prevent safe completion. An
                // observer failure never reaches this branch.
                let _ = child.kill_tree();
            }
        }
        if let Some(parser) = &mut parser {
            parser.finish();
        }
        if let Some(error) = error {
            return Err(error.into());
        }
        Ok(())
    });
    if let Err(error) = result {
        let _ = child.kill_tree();
        let _ = child.wait();
        return Err(error);
    }
    let status = child.wait()?;
    Ok((
        std::process::Output {
            status,
            stdout: captured_stdout,
            stderr: captured_stderr,
        },
        timed_out,
    ))
}

/// One observed access attempt. Failure text does not classify authentication.
#[derive(Debug)]
pub enum AccessResult {
    Succeeded,
    Failed(String),
    TimedOut,
}

/// Test actual Git access without interpreting configuration or retrying.
/// A neutral working directory prevents an unrelated current checkout from
/// contributing local configuration when no repository context is available.
pub fn probe_access(dir: Option<&Path>, remote: &str, timeout: Duration) -> Result<AccessResult> {
    let mut execution = crate::git_policy::execution();
    execution.mode = crate::git_policy::Mode::Parallel;
    execution.detached = true;
    let mut command = crate::git_process::command(
        std::ffi::OsStr::new("git"),
        true,
        execution.launcher.as_deref(),
    )?;
    let neutral = if dir.is_none() {
        Some(tempfile::tempdir()?)
    } else {
        None
    };
    scrub_git_discovery_env(&mut command);
    command.args(["ls-remote", "--quiet", "--", remote]);
    command
        .current_dir(dir.unwrap_or_else(|| neutral.as_ref().expect("neutral Git context").path()));
    command.env("GIT_OPTIONAL_LOCKS", "0");
    let _display = progress::Progress::start("Checking remote access");
    let (output, timed_out) = capture_with_policy(
        &mut command,
        None,
        "Checking remote access",
        None,
        false,
        execution,
        Some(Instant::now() + timeout),
    )?;
    Ok(if timed_out {
        AccessResult::TimedOut
    } else if output.status.success() {
        AccessResult::Succeeded
    } else {
        AccessResult::Failed(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    })
}

const MAX_PROGRESS_RECORD: usize = 16 * 1024;

struct StderrProgress<'a> {
    reporter: &'a progress::Reporter,
    label: &'a str,
    pending: Vec<u8>,
    last_received: Instant,
    flushed_len: usize,
    truncated: bool,
}

impl<'a> StderrProgress<'a> {
    fn new(reporter: &'a progress::Reporter, label: &'a str) -> Self {
        Self {
            reporter,
            label,
            pending: Vec::new(),
            last_received: Instant::now(),
            flushed_len: 0,
            truncated: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.last_received = Instant::now();
        for &byte in bytes {
            if matches!(byte, b'\r' | b'\n') {
                self.publish(false);
                self.pending.clear();
                self.flushed_len = 0;
                self.truncated = false;
            } else if self.pending.len() < MAX_PROGRESS_RECORD {
                self.pending.push(byte);
            } else if !self.truncated {
                self.truncated = true;
                progress::diagnostic(
                    "Git diagnostic record exceeds live display limit; retained in error output",
                );
            }
        }
    }

    fn flush_partial(&mut self) {
        if self.flushed_len != self.pending.len()
            && !self.pending.is_empty()
            && self.last_received.elapsed() >= Duration::from_millis(200)
        {
            self.publish(true);
            self.flushed_len = self.pending.len();
        }
    }

    fn finish(&mut self) {
        self.publish(false);
    }

    fn publish(&self, partial: bool) {
        if self.truncated {
            return;
        }
        let line = String::from_utf8_lossy(&self.pending);
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let safe;
        let line = if partial {
            safe = partial_diagnostic(line);
            safe.as_str()
        } else {
            line
        };
        if let Some(value) = parse_git_progress(line) {
            let detail = value.render_detail();
            self.reporter.measured_with_fraction(
                format!("{} · {}", self.label, render_progress(&value)),
                self.label.to_owned(),
                value.phase.to_owned(),
                detail,
                value.fraction(),
            );
        } else if line.starts_with("Cloning into ") || line.starts_with("From ") {
            self.reporter
                .update(format!("{} · waiting for Git", self.label));
        } else if partial {
            // The end of a URL may arrive in a later read. Withhold its entire
            // candidate rather than flushing credentials before the final @.
            let safe = partial_diagnostic(line);
            if !safe.is_empty() {
                progress::diagnostic(safe);
            }
        } else if self.flushed_len != self.pending.len() || line.contains("://") {
            progress::diagnostic(line);
        }
    }
}

fn partial_diagnostic(line: &str) -> String {
    if let Some(scheme) = line.find("://") {
        let start = line[..scheme]
            .rfind(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '.'))
            .map_or(0, |i| i + 1);
        format!("{}[URL pending]", &line[..start])
    } else {
        line.to_owned()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct GitProgress<'a> {
    phase: &'a str,
    percent: Option<u8>,
    detail: &'a str,
}

impl GitProgress<'_> {
    fn render_detail(&self) -> String {
        self.percent.map_or_else(
            || self.detail.to_owned(),
            |percent| format!("{percent}% {}", self.detail).trim_end().to_owned(),
        )
    }

    fn fraction(&self) -> Option<progress::Fraction> {
        self.percent.map(|percent| progress::Fraction {
            completed: u64::from(percent),
            total: 100,
        })
    }
}

fn parse_git_progress(line: &str) -> Option<GitProgress<'_>> {
    let line = line.trim().strip_prefix("remote: ").unwrap_or(line.trim());
    let (phase, values) = line.split_once(':')?;
    let values = values.trim();
    if !matches!(
        phase,
        "Enumerating objects"
            | "Counting objects"
            | "Compressing objects"
            | "Receiving objects"
            | "Resolving deltas"
            | "Updating files"
            | "Checking out files"
            | "Writing objects"
            | "Updating index"
            | "Filtering content"
            | "Repacking objects"
    ) {
        return None;
    }
    if let Some(percent_pos) = values.find('%') {
        let percent = values[..percent_pos].trim().parse::<u8>().ok()?;
        if percent > 100 {
            return None;
        }
        return Some(GitProgress {
            phase,
            percent: Some(percent),
            detail: values[percent_pos + 1..].trim(),
        });
    }
    if matches!(
        phase,
        "Enumerating objects"
            | "Counting objects"
            | "Compressing objects"
            | "Receiving objects"
            | "Resolving deltas"
            | "Updating files"
    ) && values.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some(GitProgress {
            phase,
            percent: None,
            detail: values,
        });
    }
    None
}

fn render_progress(progress: &GitProgress<'_>) -> String {
    format!("{}: {}", progress.phase, progress.render_detail())
}

pub fn default_branch(dir: &Path) -> Result<String> {
    let r = run(Some(dir), &["symbolic-ref", "refs/remotes/origin/HEAD"]);
    let ref_str = match r {
        Ok(s) => s,
        Err(_) => run(Some(dir), &["symbolic-ref", "HEAD"])
            .map_err(|e| anyhow::anyhow!("cannot detect default branch: {}", e))?,
    };
    strip_ref_branch(&ref_str, "origin")
}

/// Fetch from a local path with an explicit refspec, leaving no remote configured.
pub fn fetch_from_path(dir: &Path, source_path: &Path, refspec: &str, prune: bool) -> Result<()> {
    let src = path_str(source_path)?;
    fetch_at_url_with_refspecs(
        dir,
        src,
        &[refspec.into()],
        &["refs/remotes/origin/", "refs/tags/"],
        prune,
        true,
        false,
    )
}

/// Ask Git whether an exact ref exists, preserving failures other than an
/// ordinary missing ref so callers can fail closed on unreadable repositories.
fn exact_ref_exists(dir: &Path, git_ref: &str) -> Result<bool> {
    let output = inherited_output(
        git_command()?
            .args(["show-ref", "--verify", "--quiet", "--", git_ref])
            .current_dir(dir),
    )
    .with_context(|| format!("checking ref {} in {}", git_ref, dir.display()))?;
    if let Some(exists) = classify_show_ref_exit(output.status.code()) {
        return Ok(exists);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    bail!(
        "git show-ref --verify --quiet -- {} (in {}): {}\n{}",
        git_ref,
        dir.display(),
        output.status,
        stderr
    )
}

fn classify_show_ref_exit(code: Option<i32>) -> Option<bool> {
    match code {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Read a bare mirror's default branch, trying three sources in order.
///
/// 1. `symbolic-ref refs/remotes/origin/HEAD` — the normal path.
/// 2. The same ref read as a loose file. When the target contains characters git
///    considers invalid (e.g. `*`), `symbolic-ref` errors, and reading it raw lets
///    callers reject it with a clear message (the REFSPEC_UNSAFE guard in
///    `clone_from_mirror`).
/// 3. The mirror's own `HEAD`, for git versions that never create
///    `refs/remotes/origin/HEAD` on fetch.
///
/// `Ok(None)` authoritatively means the mirror has no branches. Read failures and
/// inconsistent non-empty mirrors return `Err`; callers must not turn those into
/// an orphan branch.
///
/// Bare mirrors write `refs/remotes/origin/HEAD` as a symref pointing at
/// `refs/heads/<branch>`, not `refs/remotes/origin/<branch>`, so the `refs/heads/`
/// arm of `strip_ref_branch` is load-bearing here and must not be removed.
pub fn default_branch_from_mirror(mirror_dir: &Path) -> Result<Option<String>> {
    let remote_head = run(
        Some(mirror_dir),
        &["symbolic-ref", "refs/remotes/origin/HEAD"],
    )
    .or_else(|_| {
        let path = mirror_dir.join("refs/remotes/origin/HEAD");
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("reading symref {}", path.display()))?;
        content
            .trim()
            .strip_prefix("ref: ")
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("not a symref: {}", path.display()))
    });
    if let Ok(ref_str) = remote_head {
        return strip_ref_branch(&ref_str, "origin").map(Some);
    }

    // Older git does not create refs/remotes/origin/HEAD when fetching into a
    // bare mirror. The mirror's own HEAD is set by `git clone --bare` from the
    // upstream default and is the reliable fallback.
    let head = run(Some(mirror_dir), &["symbolic-ref", "HEAD"])?;
    if exact_ref_exists(mirror_dir, &head)? {
        return strip_ref_branch(&head, "origin").map(Some);
    }

    let any_branch = run(
        Some(mirror_dir),
        &[
            "for-each-ref",
            "--count=1",
            "--format=%(refname)",
            "refs/heads",
        ],
    )?;
    if any_branch.is_empty() {
        return Ok(None);
    }
    anyhow::bail!(
        "mirror HEAD points at missing branch {} but the mirror is not empty",
        head
    )
}

/// Strip the remote-tracking or heads prefix from a symbolic-ref output, returning
/// just the branch name (which may itself contain slashes, e.g. `release/2.x`).
///
/// The `refs/heads/` fallback arm is load-bearing for all callers: bare mirror clones
/// write `refs/remotes/origin/HEAD` pointing to `refs/heads/<branch>`, and the HEAD
/// fallback in `default_branch` / `default_branch_for_remote` also returns a
/// `refs/heads/` ref. Do not remove it as "dead code".
fn strip_ref_branch(ref_str: &str, remote: &str) -> Result<String> {
    anyhow::ensure!(!remote.is_empty(), "remote name must not be empty");
    let remote_prefix = format!("refs/remotes/{}/", remote);
    let branch = ref_str
        .strip_prefix(&remote_prefix)
        .or_else(|| ref_str.strip_prefix("refs/heads/"))
        .ok_or_else(|| anyhow::anyhow!("unexpected ref format: {}", ref_str))?;
    anyhow::ensure!(
        !branch.is_empty(),
        "ref {} has an empty branch name",
        ref_str
    );
    Ok(branch.to_string())
}

/// Check whether a named remote exists in a repo.
pub fn has_remote(dir: &Path, name: &str) -> bool {
    run(Some(dir), &["remote", "get-url", name]).is_ok()
}

/// Return the URL configured for a named remote.
pub fn remote_get_url(dir: &Path, name: &str) -> Result<String> {
    run(Some(dir), &["remote", "get-url", name])
}

/// Return the first URL configured for a named remote, before Git rewrites it.
///
/// Unlike [`remote_get_url`], this deliberately does not apply Git's
/// `url.*.insteadOf` rewrite rules. Use this for identity and persistence;
/// transport operations may still apply the user's Git rewrite rules.
pub fn remote_get_configured_url(dir: &Path, name: &str) -> Result<String> {
    let key = format!("remote.{name}.url");
    let urls = run_sanitized(Some(dir), &["config", "--local", "--get-all", &key])?;
    urls.lines()
        .next()
        .map(ToOwned::to_owned)
        .context("remote has no configured URL")
}

/// Remove a named remote. Errors if the remote does not exist.
pub fn remove_remote(dir: &Path, name: &str) -> Result<()> {
    run(Some(dir), &["remote", "remove", name])?;
    Ok(())
}

/// Set the URL for an existing remote.
pub fn remote_set_url(dir: &Path, remote: &str, url: &str) -> Result<()> {
    run(Some(dir), &["remote", "set-url", remote, url])?;
    Ok(())
}

/// Clone from a local mirror, copying objects when the destination cannot
/// hardlink to it.
pub fn clone_local(mirror_dir: &Path, dest: &Path) -> Result<()> {
    clone_local_with_probe(mirror_dir, dest, probe_hardlinks)
}

fn clone_local_with_probe(
    mirror_dir: &Path,
    dest: &Path,
    probe: impl FnOnce(&Path, &Path) -> Result<Hardlinks>,
) -> Result<()> {
    let dest_parent = dest
        .parent()
        .context("local clone destination has no parent directory")?;
    let use_hardlinks = matches!(probe(mirror_dir, dest_parent)?, Hardlinks::Supported);
    let src = path_str(mirror_dir)?;
    let dst = path_str(dest)?;
    let mut args = vec!["clone", "--local"];
    if !use_hardlinks {
        args.push("--no-hardlinks");
    }
    args.push("--progress");
    args.extend([src, dst]);
    run_with_progress(Some(dest_parent), &args, "Cloning...", false)?;
    Ok(())
}

/// Whether one directory can hold a hardlink to a file in another.
#[derive(Debug)]
pub enum Hardlinks {
    /// A link was created, then removed again.
    Supported,
    /// The link attempt failed with the enclosed filesystem error.
    Unsupported(io::Error),
}

/// Probe the operation Git uses to share objects in a local clone.
///
/// This asks the filesystem directly instead of comparing device identifiers,
/// which is portable and also detects filesystems that refuse hardlinks for
/// other reasons. The source is removed on drop; removing a created link is
/// best-effort.
pub fn probe_hardlinks(from_dir: &Path, into_dir: &Path) -> Result<Hardlinks> {
    let src = tempfile::Builder::new()
        .prefix(".wsp-hardlink-probe")
        .tempfile_in(from_dir)
        .with_context(|| format!("creating a probe file in {}", from_dir.display()))?;
    let name = src
        .path()
        .file_name()
        .expect("tempfile_in always yields a path with a file name");
    let dest = into_dir.join(format!("{}.link", name.to_string_lossy()));

    match fs::hard_link(src.path(), &dest) {
        Ok(()) => {
            let _ = fs::remove_file(&dest);
            Ok(Hardlinks::Supported)
        }
        Err(e) => Ok(Hardlinks::Unsupported(e)),
    }
}

// `#[cfg(test)]` (not `any(test, feature = "test-utils")`) is intentional
// here: this helper is only used by wsp-core's own unit tests and is not
// needed by the binary crate's test suite. If it ever is needed cross-crate,
// promote the gate to `any(test, feature = "test-utils")` like fetch_remote_prune.
/// Fetch an explicitly named clone remote. Workspace-local operations use this
/// when a shared mirror is unavailable; naming the remote avoids Git selecting
/// a branch-dependent default.
pub fn fetch_remote(dir: &Path, remote: &str, prune: bool) -> Result<()> {
    let refspecs = remote_fetch_refspecs(dir, remote)?;
    let url = remote_get_configured_url(dir, remote)?;
    fetch_remote_at_url_with_refspecs(dir, remote, &url, &refspecs, prune)
}

/// Fetch a remote-tracking namespace using the URL captured by the caller.
///
/// The explicit URL and refspec prevent Git from re-reading a concurrently
/// modified clone configuration between workspace ownership validation and the
/// fetch. Workspace refreshes must update remote-tracking refs only.
pub fn fetch_remote_at_url(dir: &Path, remote: &str, url: &str, prune: bool) -> Result<()> {
    let refspecs = remote_fetch_refspecs(dir, remote)?;
    fetch_remote_at_url_with_refspecs(dir, remote, url, &refspecs, prune)
}

/// Fetch using refspecs captured with the configured remote URL.
///
/// The caller must obtain both values before beginning the staged transport.
/// This prevents a concurrent replacement of clone configuration from changing
/// either the endpoint or the set of remote-tracking refs being refreshed.
pub fn fetch_remote_at_url_with_refspecs(
    dir: &Path,
    remote: &str,
    url: &str,
    refspecs: &[String],
    prune: bool,
) -> Result<()> {
    let prefix = format!("refs/remotes/{remote}/");
    fetch_at_url_with_refspecs(dir, url, refspecs, &[&prefix], prune, false, true)
}

fn fetch_at_url_with_refspecs(
    dir: &Path,
    url: &str,
    refspecs: &[String],
    namespaces: &[&str],
    prune: bool,
    auto_tags: bool,
    allow_rewrites: bool,
) -> Result<()> {
    let object_format = run_sanitized(Some(dir), &["rev-parse", "--show-object-format=storage"])?;
    let stage = FetchStage::create(dir)?;
    let stage_path = path_str(stage.path())?;

    // Fetch into a private bare repository so the clone's remote configuration
    // cannot change the selected URL or refspecs during transport. Carry Git's
    // URL rewrite rules into the stage, then import the resulting objects and
    // tracking refs without a second remote lookup in the developer's clone.
    run_clean_git(
        None,
        &[
            "init",
            "--quiet",
            "--bare",
            "--object-format",
            &object_format,
            stage_path,
        ],
    )?;
    seed_fetch_stage(dir, stage.path())?;
    let mut args = vec!["fetch", "--porcelain", "--progress"];
    if !auto_tags {
        args.push("--no-tags");
    }
    if prune {
        args.push("--prune");
    }
    args.extend(["--", url]);
    args.extend(refspecs.iter().map(String::as_str));
    // Resolve includeIf.gitdir from the real repository, not this temporary
    // bare stage, so scoped credential and TLS settings still apply.
    let fetched = run_clean_git_with_config(Some(stage.path()), &args, Some(dir), allow_rewrites)?;
    let staged_refs = fetched_refs(&fetched, namespaces)?;
    import_staged_fetch(dir, stage.path(), namespaces, refspecs, prune, &staged_refs)?;
    Ok(())
}

const FETCH_STAGE_PREFIX: &str = "wsp-fetch-";

/// The private repository one fetch downloads into.
///
/// It lives in the Git directory the fetch is about to update. A killed fetch
/// cannot clean up after itself, and Git never reports what is in there as a
/// change to the working tree. It is also the one place a fetch is certain to
/// be able to write: a sandbox may expose nothing outside the workspace.
struct FetchStage {
    // Fields drop in order: the stage must be gone before its lock is released.
    dir: tempfile::TempDir,
    _in_use: fs::File,
}

impl FetchStage {
    /// Every live stage holds a shared lock, which the operating system
    /// releases however its process ends. Getting the lock exclusively
    /// therefore proves that all existing stages are abandoned.
    fn create(repo: &Path) -> Result<Self> {
        let git_dir = git_common_dir(repo)?;
        let lock_path = git_dir.join("wsp-fetch.lock");
        let in_use = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("opening lock file {}", lock_path.display()))?;
        if in_use.try_lock().is_ok() {
            for entry in fs::read_dir(&git_dir)?.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with(FETCH_STAGE_PREFIX) {
                    // A Git child that outlived its wsp can still be writing
                    // here. Whatever survives is left for the next fetch.
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
            in_use.unlock()?;
        }
        in_use
            .lock_shared()
            .with_context(|| format!("locking {}", lock_path.display()))?;
        let dir = tempfile::Builder::new()
            .prefix(FETCH_STAGE_PREFIX)
            .tempdir_in(&git_dir)
            .with_context(|| format!("creating a private fetch stage in {}", git_dir.display()))?;
        Ok(Self {
            dir,
            _in_use: in_use,
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// The Git directory shared by a repository and all of its linked worktrees.
fn git_common_dir(dir: &Path) -> Result<PathBuf> {
    run_sanitized(
        Some(dir),
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map(PathBuf::from)
}

/// Git uses an alternate object database and its refs for fetch negotiation.
/// Borrow the cache without copying its objects or refs into the stage.
fn seed_fetch_stage(dir: &Path, stage: &Path) -> Result<()> {
    let _progress =
        progress::Progress::start(operation_label(Some(dir), "preparing cached objects"));
    let objects = run_sanitized(
        Some(dir),
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
    )?;
    // Git alternates use C-style quoting for paths containing line separators.
    let objects = objects
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    fs::write(
        stage.join("objects/info/alternates"),
        format!("\"{objects}\"\n"),
    )?;
    // A borrowed shallow commit must remain a traversal boundary in the stage.
    let shallow = run_sanitized(
        Some(dir),
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "shallow",
        ],
    )?;
    match fs::copy(&shallow, stage.join("shallow")) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("borrowing shallow fetch boundaries"),
    }
    Ok(())
}

/// Fetch porcelain reports the destination spelling selected by Git before
/// loose-ref directory names can be folded by a case-insensitive filesystem.
fn fetched_refs(
    output: &str,
    namespaces: &[&str],
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut refs = std::collections::BTreeMap::new();
    for line in output.lines() {
        let (flag, data) = line
            .split_once(' ')
            .context("missing Git fetch porcelain status")?;
        let fields: Vec<_> = data.split_whitespace().collect();
        if !matches!(flag, "" | "*" | "+" | "=" | "t")
            || fields.len() != 3
            || ![fields[0], fields[1]].iter().all(|oid| {
                (oid.len() == 40 || oid.len() == 64)
                    && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        {
            bail!("invalid Git fetch porcelain output {line:?}");
        }
        let name = fields[2];
        if !namespaces.iter().any(|prefix| name.starts_with(prefix)) {
            bail!("fetched ref outside selected namespaces {name:?}");
        }
        // Preserve the clone's symbolic origin/HEAD convenience ref, matching
        // the namespace enumeration used for existing refs.
        if namespaces
            .iter()
            .any(|prefix| name == format!("{prefix}HEAD"))
        {
            continue;
        }
        refs.insert(name.to_owned(), fields[1].to_owned());
    }
    Ok(refs)
}

/// Run Git with the user's transport settings but without remote configuration
/// that could replace a URL or refspec chosen by wsp.
fn run_clean_git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    run_clean_git_with_config(dir, args, dir, true)
}

fn run_clean_git_with_config(
    dir: Option<&Path>,
    args: &[&str],
    config_dir: Option<&Path>,
    allow_rewrites: bool,
) -> Result<String> {
    let mut command = git_command()?;
    sanitize_repository_environment(&mut command);
    preserve_transport_git_config(&mut command, config_dir, allow_rewrites)?;
    command
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_OPTIONAL_LOCKS", "0");
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let label = if args.first() == Some(&"clone") {
        clone_label(args)
    } else {
        operation_label(
            config_dir.or(dir),
            args.first().copied().unwrap_or("command"),
        )
    };
    let initial = if args.first() == Some(&"fetch") {
        format!("{label} · waiting for upstream")
    } else {
        label.clone()
    };
    let display = progress::Progress::start(&initial);
    let output = if args
        .first()
        .is_some_and(|arg| matches!(*arg, "fetch" | "clone" | "repack"))
    {
        capture_with_progress(&mut command, &display.reporter(), &label, None, true)?
    } else {
        inherited_output(&mut command)?
    };
    if !output.status.success() {
        bail!(
            "git {}{}: {}\n{}",
            args.join(" "),
            dir.map(|path| format!(" (in {})", path.display()))
                .unwrap_or_default(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Copy staged objects into `dir` and update only the selected
/// remote-tracking namespace. No URL is supplied to a Git command here.
struct TemporaryPackKeeps(Vec<PathBuf>);

impl Drop for TemporaryPackKeeps {
    fn drop(&mut self) {
        for keep in &self.0 {
            let _ = fs::remove_file(keep);
        }
    }
}

fn import_staged_fetch(
    dir: &Path,
    stage: &Path,
    namespaces: &[&str],
    refspecs: &[String],
    prune: bool,
    staged: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    let _progress =
        progress::Progress::start(operation_label(Some(dir), "importing fetched objects"));
    let owned = run_clean_git(Some(stage), &["count-objects", "-v"])?;
    let empty = owned.lines().any(|line| line == "count: 0")
        && owned.lines().any(|line| line == "in-pack: 0");
    if !empty {
        // Recognize objects promised by the borrowed cache's .promisor packs.
        // This stage-only marker lets repack exclude missing promised objects
        // without changing the clone's remotes or filtering the transport.
        run_clean_git(
            Some(stage),
            &["config", "remote.wsp-cache.promisor", "true"],
        )?;
        run_clean_git(
            Some(stage),
            &["repack", "-a", "-d", "--local", "--no-write-bitmap-index"],
        )?;
    }
    let pack_dir = stage.join("objects/pack");
    let target_pack_dir = PathBuf::from(run_sanitized(
        Some(dir),
        &["rev-parse", "--git-path", "objects/pack"],
    )?);
    let target_pack_dir = if target_pack_dir.is_absolute() {
        target_pack_dir
    } else {
        dir.join(target_pack_dir)
    };
    let import_lock = PathBuf::from(run_sanitized(
        Some(dir),
        &["rev-parse", "--git-path", "wsp-direct-fetch-import"],
    )?);
    let import_lock = if import_lock.is_absolute() {
        import_lock
    } else {
        dir.join(import_lock)
    };
    // The import owns a clone-local object/ref transaction. Serializing it
    // makes recovery of a killed predecessor's marked keeper safe.
    let _import_lock = FileLock::acquire(&import_lock, Duration::from_secs(30))?;
    // A killed prior import cannot run its Drop cleanup. Its marked keeper has
    // no committed refs, so release it before starting the next import.
    for entry in fs::read_dir(&target_pack_dir)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "keep")
            && fs::read_to_string(&path).is_ok_and(|message| message == "wsp direct fetch\n")
        {
            fs::remove_file(path)?;
        }
    }
    let mut keep_files = TemporaryPackKeeps(Vec::new());
    for entry in fs::read_dir(&pack_dir)
        .with_context(|| format!("reading staged pack directory {}", pack_dir.display()))?
    {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("pack") {
            continue;
        }
        let mut source = fs::File::open(&path)
            .with_context(|| format!("opening staged object pack {}", path.display()))?;
        let mut command = git_command()?;
        sanitize_repository_environment(&mut command);
        command
            .args([
                "index-pack",
                "-v",
                "--stdin",
                "--fix-thin",
                "--keep=wsp direct fetch",
            ])
            .current_dir(dir)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let label = operation_label(Some(dir), "indexing fetched objects");
        let display = progress::Progress::start(&label);
        let output = capture_with_progress(
            &mut command,
            &display.reporter(),
            &label,
            Some(&mut source),
            true,
        )?;
        if !output.status.success() {
            bail!(
                "git index-pack (in {}): {}\n{}",
                dir.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim(),
            );
        }
        // `--keep` protects the imported pack until its refs are committed,
        // so a concurrent Git maintenance run cannot discard it while this
        // transaction is in progress.  Its stdout names the target pack.
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            // index-pack's porcelain uses a literal `\t` separator; accept
            // a tab as well for Git versions that render the separator.
            let Some((kind, hash)) = line.rsplit_once("\t").or_else(|| line.rsplit_once('\t'))
            else {
                continue;
            };
            if kind != "keep"
                || !((hash.len() == 40 || hash.len() == 64)
                    && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            {
                continue;
            }
            keep_files
                .0
                .push(target_pack_dir.join(format!("pack-{hash}.keep")));
        }
    }

    let mut stage_aliases = std::collections::BTreeMap::new();
    for prefix in namespaces {
        stage_aliases.extend(tracking_refs(stage, prefix)?);
    }
    let case_aliases = stage_aliases != *staged;
    if case_aliases {
        // Packing removes loose-ref directories. Updating each canonical
        // directory spelling separately then packing it preserves that
        // spelling, even when the filesystem aliases Kern/ and kern/.
        run_sanitized(Some(dir), &["pack-refs", "--all", "--prune"])?;
    }
    let mut existing = std::collections::BTreeMap::new();
    for prefix in namespaces {
        existing.extend(tracking_refs(dir, prefix)?);
    }
    let mut batches: std::collections::BTreeMap<&str, String> = std::collections::BTreeMap::new();
    for (name, oid) in staged {
        // Ordinary fetch auto-follows only tags reachable from fetched
        // branches, and never force-moves an existing local tag.
        if name.starts_with("refs/tags/") && existing.contains_key(name) {
            continue;
        }
        let directory = if case_aliases {
            name.rsplit_once('/').context("ref without namespace")?.0
        } else {
            ""
        };
        let input = batches.entry(directory).or_default();
        // In stdin transactions `no-deref` applies to the next ref command.
        input.push_str("option no-deref\n");
        input.push_str(&format!("update {name} {oid}\n"));
    }
    let mut deletions = String::new();
    if prune {
        for name in existing
            .keys()
            .filter(|name| !staged.contains_key(*name))
            // Git's ordinary fetch does not prune tags merely because a
            // branch disappeared; keep that mirror behavior.
            .filter(|name| !name.starts_with("refs/tags/"))
            .filter(|name| {
                refspecs
                    .iter()
                    .any(|refspec| refspec_destination_matches(name, refspec))
            })
        {
            deletions.push_str("option no-deref\n");
            deletions.push_str(&format!("delete {name}\n"));
        }
    }
    // On a case-sensitive filesystem, retain the single atomic transaction.
    // Case aliases need pruning before their replacement directory is written,
    // followed by one transaction per directory spelling. Failures remain
    // retryable and never touch local branches through symbolic tracking refs.
    if !deletions.is_empty() {
        batches.entry("").or_default().insert_str(0, &deletions);
    }
    let result = (|| {
        for updates in batches.values() {
            update_ref_transaction(dir, updates)?;
            if case_aliases {
                run_sanitized(Some(dir), &["pack-refs", "--all", "--prune"])?;
            }
        }
        Ok(())
    })();
    // Once the ref transaction has finished, this process no longer needs
    // its transient protection. Only remove keep files named by our own
    // index-pack output; another Git process may have pre-existing keep files.
    for keep in keep_files.0.drain(..) {
        if let Err(error) = fs::remove_file(&keep)
            && error.kind() != io::ErrorKind::NotFound
            && result.is_ok()
        {
            return Err(error)
                .with_context(|| format!("removing temporary pack protection {}", keep.display()));
        }
    }
    result
}

/// Import only direct refs: a developer-owned symbolic tracking ref must
/// never redirect an update or deletion into a local branch.
fn update_ref_transaction(dir: &Path, updates: &str) -> Result<()> {
    let input = format!("start\n{updates}prepare\ncommit\n");
    let mut command = git_command()?;
    sanitize_repository_environment(&mut command);
    command
        .args(["update-ref", "--stdin"])
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let label = operation_label(Some(dir), "publishing fetched refs");
    let display = progress::Progress::start(&label);
    let mut input = io::Cursor::new(input.as_bytes());
    let output = capture_with_progress(
        &mut command,
        &display.reporter(),
        &label,
        Some(&mut input),
        true,
    )?;
    if !output.status.success() {
        bail!(
            "git update-ref (in {}): {}\n{}",
            dir.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
        );
    }
    Ok(())
}

/// Whether `name` is a destination selected by a configured fetch refspec.
/// Git's `--prune` only deletes stale refs covered by a refspec; a tracking
/// ref outside that mapping is developer-owned state and must survive.
fn refspec_destination_matches(name: &str, refspec: &str) -> bool {
    let Some((_, destination)) = refspec.trim_start_matches('+').split_once(':') else {
        return false;
    };
    match destination.split_once('*') {
        Some((prefix, suffix)) if !suffix.contains('*') => {
            name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
        }
        Some(_) => false,
        None => name == destination,
    }
}

fn tracking_refs(dir: &Path, prefix: &str) -> Result<std::collections::BTreeMap<String, String>> {
    let output = run_sanitized(
        Some(dir),
        &["for-each-ref", "--format=%(refname) %(objectname)", prefix],
    )?;
    output
        .lines()
        .map(|line| {
            let (name, oid) = line
                .split_once(' ')
                .context("malformed Git tracking ref output")?;
            // A clone's origin/HEAD is a symbolic ref to one of the tracking
            // refs. The staged fetch carries branch refs only; leave that
            // local symbolic convenience ref alone rather than attempting a
            // conflicting transaction update through its referent.
            if name == format!("{prefix}HEAD") {
                return Ok(None);
            }
            if !name.starts_with(prefix)
                || !oid.bytes().all(|byte| byte.is_ascii_hexdigit())
                || !(oid.len() == 40 || oid.len() == 64)
            {
                bail!("invalid staged tracking ref {line:?}");
            }
            Ok(Some((name.to_owned(), oid.to_owned())))
        })
        .filter_map(|entry: Result<Option<_>>| entry.transpose())
        .collect()
}

/// Reject fetch refspecs that could write a local branch or arbitrary ref.
/// Workspace refreshes may use a developer-controlled clone, but may only
/// update that clone's remote-tracking namespace.
pub fn validate_remote_fetch_refspecs(dir: &Path, remote: &str) -> Result<()> {
    remote_fetch_refspecs(dir, remote).map(|_| ())
}

/// Read and validate every configured fetch refspec that may update a clone.
///
/// A staged direct fetch reuses these exact refspecs.  The validator therefore
/// accepts every normal remote-tracking namespace below the selected remote,
/// including a user's safe `origin/notes/*` or `origin/tags/*` mapping.
pub fn remote_fetch_refspecs(dir: &Path, remote: &str) -> Result<Vec<String>> {
    let key = format!("remote.{remote}.fetch");
    let refspecs = run_sanitized(Some(dir), &["config", "--local", "--get-all", &key])
        .with_context(|| format!("reading fetch refspecs for remote {remote}"))?;
    let allowed = format!("refs/remotes/{remote}/");
    let mut validated = Vec::new();
    for refspec in refspecs.lines() {
        let Some((_, destination)) = refspec.trim_start_matches('+').split_once(':') else {
            bail!("remote {remote} has unsafe fetch refspec {refspec:?}");
        };
        if !destination.starts_with(&allowed) {
            bail!("remote {remote} fetch refspec {refspec:?} writes outside {allowed}");
        }
        validated.push(refspec.to_owned());
    }
    if validated.is_empty() {
        bail!("remote {remote} has no fetch refspecs");
    }
    Ok(validated)
}

// Kept for binary-crate tests that exercise prune behavior through the shared
// test-utils feature.
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn fetch_remote_prune(dir: &Path, remote: &str) -> Result<()> {
    fetch_remote(dir, remote, true)
}

pub fn checkout_new_branch(dir: &Path, branch: &str, start_point: &str) -> Result<()> {
    run(
        Some(dir),
        &["checkout", "-b", branch, "--no-track", start_point],
    )?;
    Ok(())
}

/// Like [`checkout_new_branch`] but uses `--track` instead of `--no-track`,
/// so the new branch automatically tracks `start_point` for push/pull.
/// Use only when `start_point` is the correct upstream (e.g. `origin/<branch>`
/// for a branch that already exists remotely).
pub(crate) fn checkout_new_branch_tracking(
    dir: &Path,
    branch: &str,
    start_point: &str,
) -> Result<()> {
    run(
        Some(dir),
        &["checkout", "-b", branch, "--track", start_point],
    )?;
    Ok(())
}

pub fn checkout_orphan(dir: &Path, branch: &str) -> Result<()> {
    run(Some(dir), &["checkout", "--orphan", branch])?;
    Ok(())
}

pub fn branch_rename(dir: &Path, old: &str, new: &str) -> Result<()> {
    run(Some(dir), &["branch", "-m", old, new])?;
    Ok(())
}

pub fn checkout(dir: &Path, ref_or_branch: &str) -> Result<()> {
    run(Some(dir), &["checkout", ref_or_branch])?;
    Ok(())
}

pub fn default_branch_for_remote(dir: &Path, remote: &str) -> Result<String> {
    let ref_path = format!("refs/remotes/{}/HEAD", remote);
    let r = run(Some(dir), &["symbolic-ref", &ref_path]);
    let ref_str = match r {
        Ok(s) => s,
        Err(_) => run(Some(dir), &["symbolic-ref", "HEAD"])
            .map_err(|e| anyhow::anyhow!("cannot detect default branch for {}: {}", remote, e))?,
    };

    strip_ref_branch(&ref_str, remote)
}

pub fn remote_set_head(dir: &Path, remote: &str, branch: &str) -> Result<()> {
    run(Some(dir), &["remote", "set-head", remote, branch])?;
    Ok(())
}

pub fn branch_is_merged(dir: &Path, branch: &str, target: &str) -> Result<bool> {
    let mut cmd = git_command()?;
    cmd.args(["merge-base", "--is-ancestor", branch, target]);
    cmd.current_dir(dir);
    let output = inherited_output(&mut cmd)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!(
                "git merge-base --is-ancestor (in {}): {}\n{}",
                dir.display(),
                output.status,
                stderr
            );
        }
    }
}

/// Detects if a branch was squash-merged into target using the commit-tree + cherry algorithm.
pub fn branch_is_squash_merged(dir: &Path, branch: &str, target: &str) -> Result<bool> {
    let mb = match try_merge_base(dir, branch, target)? {
        Some(mb) => mb,
        None => return Ok(false), // unrelated histories cannot be squash-merged
    };
    let tree = run(Some(dir), &["rev-parse", &format!("{}^{{tree}}", branch)])?;
    let env = [
        ("GIT_AUTHOR_NAME", "wsp"),
        ("GIT_AUTHOR_EMAIL", "wsp@localhost"),
        ("GIT_COMMITTER_NAME", "wsp"),
        ("GIT_COMMITTER_EMAIL", "wsp@localhost"),
    ];
    let temp_commit = run_with_env(
        Some(dir),
        &["commit-tree", &tree, "-p", &mb, "-m", "_"],
        &env,
    )?;
    let cherry_out = run(Some(dir), &["cherry", target, &temp_commit])?;
    Ok(cherry_out.starts_with('-'))
}

/// Detects if a branch's changes are already present in target by comparing file contents.
/// This catches squash merges where the cherry/patch-id algorithm fails due to diverged context
/// (e.g. when the branch was not rebased onto target before the squash merge).
pub fn is_content_merged(dir: &Path, branch: &str, target: &str) -> Result<bool> {
    let mb = match try_merge_base(dir, branch, target)? {
        Some(mb) => mb,
        None => return Ok(false), // unrelated histories cannot have content merged
    };
    let files = changed_paths(dir, &mb, branch)?;
    if files.is_empty() {
        // No file changes on this branch; can't determine squash-merge from content alone
        return Ok(false);
    }
    let mut cmd = git_command()?;
    cmd.args(["diff", "--quiet", target, branch, "--"]);
    cmd.args(&files);
    cmd.current_dir(dir);
    let output = inherited_output(&mut cmd)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!(
                "git diff --quiet (in {}): {}\n{}",
                dir.display(),
                output.status,
                stderr
            );
        }
    }
}

/// Paths that differ between two revisions.
///
/// `-z` prints each path as it is. Without it Git quotes a path that contains
/// a non-ASCII byte, a quote, a backslash or a control character, and the
/// quoted text passed back to Git names no file.
fn changed_paths(dir: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let out = run(Some(dir), &["diff", "--name-only", "-z", from, to])?;
    Ok(out
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

/// Detects if merging `branch` into `target` would change nothing, by asking
/// Git to perform the merge in memory and comparing the result to `target`.
///
/// This catches a squash merge after `target` has moved on in the same files,
/// where the patch-id comparison fails (the squash commit's context differs)
/// and the content comparison fails (the files now differ for unrelated
/// reasons). A merge that conflicts adds something, so it is not merged.
pub(crate) fn merge_adds_nothing(dir: &Path, branch: &str, target: &str) -> Result<bool> {
    let mb = match try_merge_base(dir, branch, target)? {
        Some(mb) => mb,
        None => return Ok(false), // unrelated histories cannot be merged
    };
    // A branch with no file changes of its own (an empty commit, or changes that
    // cancel out) trivially merges to nothing. That says nothing about whether
    // its commits were merged, so, like `is_content_merged`, leave it undecided.
    if changed_paths(dir, &mb, branch)?.is_empty() {
        return Ok(false);
    }
    let mut cmd = git_command()?;
    cmd.args(["merge-tree", "--write-tree", target, branch]);
    cmd.current_dir(dir);
    sanitize_repository_environment(&mut cmd);
    let output = inherited_output(&mut cmd)?;
    match output.status.code() {
        Some(0) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let merged = stdout.lines().next().unwrap_or("").trim();
            let current = run(Some(dir), &["rev-parse", &format!("{}^{{tree}}", target)])?;
            Ok(!merged.is_empty() && merged == current)
        }
        // Conflicts: the branch has changes the target lacks.
        Some(1) => Ok(false),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!(
                "git merge-tree (in {}): {}\n{}",
                dir.display(),
                output.status,
                stderr
            );
        }
    }
}

pub fn remote_branch_exists(dir: &Path, branch: &str) -> bool {
    let remote_ref = format!("refs/remotes/origin/{}", branch);
    ref_exists(dir, &remote_ref)
}

/// Composite safety check for a workspace branch.
/// Checks in order: merged → squash-merged → pushed to remote → unmerged.
/// Fails closed: any git error during the merge probes returns `Unmerged`
/// rather than silently downgrading to `PushedToRemote`.
///
/// `branch` may be a short name or a full `refs/heads/` name. Git resolves a
/// short name to a tag of the same name first, so pass the full name when the
/// answer must be about the branch.
pub fn branch_safety(dir: &Path, branch: &str, target: &str) -> BranchSafety {
    match branch_is_merged(dir, branch, target) {
        Ok(true) => return BranchSafety::Merged,
        Ok(false) => {}
        Err(_) => return BranchSafety::Unmerged,
    }
    match branch_is_squash_merged(dir, branch, target) {
        Ok(true) => return BranchSafety::SquashMerged,
        Ok(false) => {}
        Err(_) => return BranchSafety::Unmerged,
    }
    match is_content_merged(dir, branch, target) {
        Ok(true) => return BranchSafety::SquashMerged,
        Ok(false) => {}
        Err(_) => return BranchSafety::Unmerged,
    }
    match merge_adds_nothing(dir, branch, target) {
        Ok(true) => return BranchSafety::SquashMerged,
        Ok(false) => {}
        Err(_) => return BranchSafety::Unmerged,
    }
    let name = branch.strip_prefix(LOCAL_BRANCH_PREFIX).unwrap_or(branch);
    if remote_branch_exists(dir, name) {
        return BranchSafety::PushedToRemote;
    }
    BranchSafety::Unmerged
}

const LOCAL_BRANCH_PREFIX: &str = "refs/heads/";

/// A branch in `refs/heads/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalBranch {
    /// Name without `refs/heads/`.
    pub name: String,
    /// Whether HEAD is on this branch.
    pub checked_out: bool,
}

impl LocalBranch {
    /// The full ref name, which no tag can shadow.
    pub fn refname(&self) -> String {
        format!("{LOCAL_BRANCH_PREFIX}{}", self.name)
    }
}

pub(crate) fn local_branches(dir: &Path) -> Result<Vec<LocalBranch>> {
    list_refs(dir, "%(HEAD)%(refname)", LOCAL_BRANCH_PREFIX)?
        .iter()
        .map(|line| {
            let refname = line.trim_start_matches([' ', '*']);
            let name = refname
                .strip_prefix(LOCAL_BRANCH_PREFIX)
                .with_context(|| format!("unexpected local branch {line:?}"))?;
            Ok(LocalBranch {
                name: name.to_string(),
                checked_out: line.starts_with('*'),
            })
        })
        .collect()
}

/// List refs, failing if Git could not read one of them.
///
/// `for-each-ref` skips an unreadable ref with a warning and still exits 0, so
/// anything on stderr means the list may be incomplete.
fn list_refs(dir: &Path, format: &str, pattern: &str) -> Result<Vec<String>> {
    let mut cmd = git_command()?;
    cmd.args(["for-each-ref", &format!("--format={format}"), pattern]);
    cmd.current_dir(dir);
    let output = inherited_output(&mut cmd)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || !stderr.trim().is_empty() {
        bail!(
            "git for-each-ref {} (in {}): {}\n{}",
            pattern,
            dir.display(),
            output.status,
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// The message of each stash entry, newest first.
pub(crate) fn stash_messages(dir: &Path) -> Result<Vec<String>> {
    // `git stash list` reads the reflog, and prints nothing if that is gone
    // while the stash itself remains. The ref says whether there is a stash.
    if list_refs(dir, "%(refname)", "refs/stash")?.is_empty() {
        return Ok(vec![]);
    }
    let out = run(Some(dir), &["stash", "list", "--format=%gs"])?;
    if out.is_empty() {
        return Ok(vec!["no message".to_string()]);
    }
    Ok(out.lines().map(str::to_string).collect())
}

/// Count the commits on `refname` that no `origin` tracking ref contains.
pub(crate) fn commits_not_on_origin(dir: &Path, refname: &str) -> Result<u32> {
    let out = run(
        Some(dir),
        &["rev-list", "--count", refname, "--not", "--remotes=origin"],
    )?;
    out.parse()
        .with_context(|| format!("unexpected commit count {out:?} for {refname}"))
}

pub fn branch_exists(dir: &Path, branch: &str) -> bool {
    let ref_path = format!("refs/heads/{}", branch);
    run(Some(dir), &["rev-parse", "--verify", &ref_path]).is_ok()
}

pub fn ref_exists(dir: &Path, git_ref: &str) -> bool {
    run(Some(dir), &["rev-parse", "--verify", git_ref]).is_ok()
}

pub(crate) fn update_ref(dir: &Path, refname: &str, target: &str) -> Result<()> {
    run(Some(dir), &["update-ref", "--no-deref", refname, target])?;
    Ok(())
}

pub fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> bool {
    run(
        Some(dir),
        &["merge-base", "--is-ancestor", ancestor, descendant],
    )
    .is_ok()
}

pub fn branch_current(dir: &Path) -> Result<String> {
    run(Some(dir), &["rev-parse", "--abbrev-ref", "HEAD"])
}

/// Whether any ref in this repository resolves to a commit.
///
/// This distinguishes a genuinely empty repository, which has no initial
/// commit yet, from an unborn branch in a repository that already has history.
pub fn has_any_commit(dir: &Path) -> Result<bool> {
    Ok(!run(Some(dir), &["rev-list", "--all", "--max-count=1"])?.is_empty())
}

/// Resolved upstream reference for the current branch.
pub enum UpstreamRef {
    /// @{upstream} tracking branch exists.
    Tracking,
    /// No tracking branch; fell back to origin/<default>.
    DefaultBranch(String),
    /// Nothing available — use HEAD.
    Head,
}

/// Probe once and return the best upstream reference.
///
/// Resolution order:
/// 1. `@{upstream}` — tracking branch is configured → `Tracking`
/// 2. `default_branch()` — tries `refs/remotes/origin/HEAD`, then
///    `git symbolic-ref HEAD` as fallback → `DefaultBranch`
/// 3. Both fail (e.g. origin/HEAD absent AND detached HEAD) → `Head`
///
/// In practice `Head` is rare: `default_branch` falls back to
/// `symbolic-ref HEAD`, which succeeds on any non-detached checkout.
/// Tests that need `Head` must remove origin/HEAD *and* detach HEAD.
pub fn resolve_upstream_ref(dir: &Path) -> UpstreamRef {
    if run(Some(dir), &["rev-parse", "--verify", "@{upstream}"]).is_ok() {
        return UpstreamRef::Tracking;
    }
    if let Ok(branch) = default_branch(dir) {
        return UpstreamRef::DefaultBranch(branch);
    }
    UpstreamRef::Head
}

pub fn merge_base(dir: &Path, a: &str, b: &str) -> Result<String> {
    run(Some(dir), &["merge-base", a, b])
}

/// Like `merge_base`, but distinguishes "no common ancestor" (exit 1) from a
/// true git error (exit 128). Returns `Ok(None)` for unrelated histories and
/// `Err` only for genuine failures.
fn try_merge_base(dir: &Path, a: &str, b: &str) -> Result<Option<String>> {
    let mut cmd = git_command()?;
    cmd.args(["merge-base", a, b]);
    cmd.current_dir(dir);
    let output = inherited_output(&mut cmd)?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None), // unrelated histories — no common ancestor
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!(
                "git merge-base (in {}): {}\n{}",
                dir.display(),
                output.status,
                stderr
            )
        }
    }
}

pub fn ahead_count(dir: &Path) -> Result<u32> {
    ahead_count_from(dir, &resolve_upstream_ref(dir))
}

pub fn ahead_count_from(dir: &Path, upstream: &UpstreamRef) -> Result<u32> {
    let range = match upstream {
        UpstreamRef::Tracking => "@{upstream}..HEAD".to_string(),
        UpstreamRef::DefaultBranch(b) => format!("origin/{}..HEAD", b),
        // UpstreamRef::Head means no tracking branch and no origin/<default>
        // could be resolved. We return 0 here, which is a conservative
        // choice that lets the caller proceed. The branch_safety check that
        // follows in workspace::remove / remove_repos catches the case where
        // the branch has never been pushed (Unmerged variant), so local-only
        // commits are not silently discarded by the 0 here.
        UpstreamRef::Head => return Ok(0),
    };
    let out = run(Some(dir), &["rev-list", "--count", &range])?;
    Ok(out.parse::<u32>().unwrap_or(0))
}

pub fn behind_count_from(dir: &Path, upstream: &UpstreamRef) -> Result<u32> {
    let range = match upstream {
        UpstreamRef::Tracking => "HEAD..@{upstream}".to_string(),
        UpstreamRef::DefaultBranch(b) => format!("HEAD..origin/{}", b),
        UpstreamRef::Head => return Ok(0),
    };
    let out = run(Some(dir), &["rev-list", "--count", &range])?;
    Ok(out.parse::<u32>().unwrap_or(0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncAction {
    UpToDate,
    FastForward { commits: u32 },
    Rebased { commits: u32 },
    Merged,
    Resumed { commits: u32 },
}

pub fn commit_count(dir: &Path, from: &str, to: &str) -> Result<u32> {
    let range = format!("{}..{}", from, to);
    let out = run(Some(dir), &["rev-list", "--count", &range])?;
    Ok(out.parse::<u32>().unwrap_or(0))
}

pub fn rebase_onto(dir: &Path, target: &str) -> Result<SyncAction> {
    let head_sha = run(Some(dir), &["rev-parse", "HEAD"])?;
    let target_sha = run(Some(dir), &["rev-parse", target])?;

    if head_sha == target_sha {
        return Ok(SyncAction::UpToDate);
    }

    // HEAD is ancestor of target → fast-forward
    if branch_is_merged(dir, "HEAD", target)? {
        let commits = commit_count(dir, "HEAD", target)?;
        run(Some(dir), &["rebase", target])?;
        return Ok(SyncAction::FastForward { commits });
    }

    // target is ancestor of HEAD → HEAD is ahead, rebase is no-op
    if branch_is_merged(dir, target, "HEAD")? {
        return Ok(SyncAction::UpToDate);
    }

    // Diverged: count commits ahead, attempt rebase
    let mb = merge_base(dir, "HEAD", target)?;
    let commits = commit_count(dir, &mb, "HEAD")?;
    match run(Some(dir), &["rebase", target]) {
        Ok(_) => Ok(SyncAction::Rebased { commits }),
        Err(e) => Err(e),
    }
}

pub fn merge_from(dir: &Path, target: &str) -> Result<SyncAction> {
    let head_sha = run(Some(dir), &["rev-parse", "HEAD"])?;
    let target_sha = run(Some(dir), &["rev-parse", target])?;

    if head_sha == target_sha {
        return Ok(SyncAction::UpToDate);
    }

    // HEAD is ancestor of target → fast-forward
    if branch_is_merged(dir, "HEAD", target)? {
        let commits = commit_count(dir, "HEAD", target)?;
        run(Some(dir), &["merge", "--ff-only", target])?;
        return Ok(SyncAction::FastForward { commits });
    }

    // target is ancestor of HEAD → HEAD is ahead, nothing to merge
    if branch_is_merged(dir, target, "HEAD")? {
        return Ok(SyncAction::UpToDate);
    }

    // Diverged: attempt merge
    match run(Some(dir), &["merge", "--no-edit", target]) {
        Ok(_) => Ok(SyncAction::Merged),
        Err(e) => Err(e),
    }
}

/// Continue an in-progress rebase after conflicts have been resolved.
///
/// Reads the rebase target SHA from Git's merge- or apply-backend state, runs
/// `git rebase --continue` with `GIT_EDITOR=true` to suppress editor prompts,
/// and returns the number of commits that were replayed on success.
/// On failure, the rebase state is left in place — the caller must handle it.
pub fn rebase_continue(dir: &Path) -> Result<SyncAction> {
    let rebase_merge = git_path(dir, "rebase-merge")?;
    let state_dir = if rebase_merge.exists() {
        rebase_merge
    } else {
        git_path(dir, "rebase-apply")?
    };
    let onto_path = state_dir.join("onto");
    let onto_sha = std::fs::read_to_string(&onto_path)
        .with_context(|| format!("read {} (no rebase in progress?)", onto_path.display()))?
        .trim()
        .to_string();
    let mut cmd = git_command()?;
    cmd.args(["rebase", "--continue"]);
    cmd.current_dir(dir);
    cmd.env("GIT_EDITOR", "true");
    let output = inherited_output(&mut cmd)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "git rebase --continue (in {}): {}\n{}",
            dir.display(),
            output.status,
            stderr
        );
    }
    let commits = commit_count(dir, &onto_sha, "HEAD")?;
    Ok(SyncAction::Resumed { commits })
}

/// Continue an in-progress merge after conflicts have been resolved.
///
/// Confirms `.git/MERGE_HEAD` is present, runs `git merge --continue` with
/// `GIT_EDITOR=true` to suppress editor prompts, and returns
/// `Resumed { commits: 1 }` on success (a merge always creates exactly one
/// new commit).  On failure, the merge state is left in place.
pub fn merge_continue(dir: &Path) -> Result<SyncAction> {
    let merge_head_path = git_path(dir, "MERGE_HEAD")?;
    if !merge_head_path.exists() {
        bail!(
            "git merge --continue (in {}): no merge in progress (MERGE_HEAD not found)",
            dir.display()
        );
    }
    let mut cmd = git_command()?;
    cmd.args(["merge", "--continue"]);
    cmd.current_dir(dir);
    cmd.env("GIT_EDITOR", "true");
    let output = inherited_output(&mut cmd)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "git merge --continue (in {}): {}\n{}",
            dir.display(),
            output.status,
            stderr
        );
    }
    Ok(SyncAction::Resumed { commits: 1 })
}

/// Detect an in-progress rebase or merge and return what kind, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InProgressOp {
    Rebase,
    Merge,
}

fn git_path(dir: &Path, path: &str) -> Result<PathBuf> {
    let path = PathBuf::from(run(Some(dir), &["rev-parse", "--git-path", path])?);
    Ok(if path.is_absolute() {
        path
    } else {
        dir.join(path)
    })
}

pub fn in_progress_op(dir: &Path) -> Option<InProgressOp> {
    let rebase_merge = git_path(dir, "rebase-merge").ok()?;
    let rebase_apply = git_path(dir, "rebase-apply").ok()?;
    let merge_head = git_path(dir, "MERGE_HEAD").ok()?;
    if rebase_merge.exists() || rebase_apply.exists() {
        Some(InProgressOp::Rebase)
    } else if merge_head.exists() {
        Some(InProgressOp::Merge)
    } else {
        None
    }
}

/// Return the branch an in-progress operation was started from.
pub fn in_progress_branch(dir: &Path, op: &InProgressOp) -> Result<String> {
    match op {
        InProgressOp::Merge => {
            let branch = branch_current(dir)?;
            if branch == "HEAD" {
                bail!("merge is in progress from a detached HEAD")
            }
            Ok(branch)
        }
        InProgressOp::Rebase => {
            let rebase_merge = git_path(dir, "rebase-merge")?;
            let state_dir = if rebase_merge.exists() {
                rebase_merge
            } else {
                git_path(dir, "rebase-apply")?
            };
            let head_name = std::fs::read_to_string(state_dir.join("head-name"))
                .context("read rebase source branch")?;
            head_name
                .trim()
                .strip_prefix("refs/heads/")
                .map(str::to_owned)
                .context("rebase source is not a local branch")
        }
    }
}

/// Ask Git's index directly whether unresolved merge entries remain.
pub fn has_unmerged_paths(dir: &Path) -> Result<bool> {
    Ok(!run(Some(dir), &["diff", "--name-only", "--diff-filter=U"])?.is_empty())
}

/// Abort an in-progress rebase or merge.
pub fn abort_in_progress(dir: &Path, op: &InProgressOp) -> Result<()> {
    match op {
        InProgressOp::Rebase => run(Some(dir), &["rebase", "--abort"]).map(|_| ()),
        InProgressOp::Merge => run(Some(dir), &["merge", "--abort"]).map(|_| ()),
    }
}

pub fn set_upstream(dir: &Path, branch: &str, upstream: &str) -> Result<()> {
    run(
        Some(dir),
        &["branch", "--set-upstream-to", upstream, branch],
    )?;
    Ok(())
}

pub fn unset_upstream(dir: &Path, branch: &str) -> Result<()> {
    run(Some(dir), &["branch", "--unset-upstream", branch])?;
    Ok(())
}

/// A linked git worktree (not the main working tree).
#[derive(Debug, Clone)]
pub struct LinkedWorktree {
    /// Absolute path to the worktree's working directory.
    pub path: std::path::PathBuf,
    /// The branch checked out in this worktree, or `None` for detached HEAD.
    pub branch: Option<String>,
    /// Whether Git considers the worktree's administrative entry safe to prune.
    pub prunable: bool,
}

/// Return all linked worktrees for a git repository.
///
/// Parses `git worktree list --porcelain`. The main worktree (at `dir`) is
/// excluded — only linked worktrees are returned. Returns an empty vec if
/// there are none; returns `Err` if the git command fails.
pub fn list_linked_worktrees(dir: &Path) -> Result<Vec<LinkedWorktree>> {
    let out = run(Some(dir), &["worktree", "list", "--porcelain"])?;
    let mut result = Vec::new();

    // Each worktree entry is a blank-line-separated stanza. The first stanza
    // is always the main worktree; skip it (i == 0).
    for (i, stanza) in out.split("\n\n").enumerate() {
        if i == 0 || stanza.trim().is_empty() {
            continue;
        }
        let mut path = None;
        let mut branch = None;
        let mut prunable = false;
        for line in stanza.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(std::path::PathBuf::from(p));
            } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
                branch = Some(b.to_string());
            } else if line == "prunable" || line.starts_with("prunable ") {
                prunable = true;
            }
        }
        if let Some(p) = path {
            result.push(LinkedWorktree {
                path: p,
                branch,
                prunable,
            });
        }
    }

    Ok(result)
}

pub fn changed_file_count(dir: &Path) -> Result<u32> {
    Ok(changed_files(dir)?.len() as u32)
}

pub fn changed_files(dir: &Path) -> Result<Vec<String>> {
    let out = run(Some(dir), &["status", "--short"])?;
    Ok(out
        .lines()
        .filter(|line| !is_in_legacy_fetch_stage(dir, line))
        .map(str::to_string)
        .collect())
}

/// LEGACY(v0.23): whether a `git status --short` line is about a fetch stage
/// in the working tree rather than the developer's work.
///
/// wsp up to 0.23 staged fetches in `<clone>/.wsp-fetch-XXXXXX` and left the
/// stage there when interrupted. Such a stage holds no lock, so nothing can
/// tell an abandoned one from one an older wsp is still using. It is therefore
/// never deleted, only not counted.
///
/// To be recognized it must be untracked, have a name wsp generates, and hold
/// nothing but what Git puts at the top of a bare repository. It may be
/// incomplete, so nothing is required to exist.
fn is_in_legacy_fetch_stage(dir: &Path, status_line: &str) -> bool {
    const GIT_ENTRIES: &[&str] = &[
        "FETCH_HEAD",
        "HEAD",
        "branches",
        "config",
        "description",
        "gc.log",
        "gc.pid",
        "hooks",
        "info",
        "logs",
        "objects",
        "packed-refs",
        "refs",
        "reftable",
        "shallow",
    ];
    let Some((name, _)) = status_line
        .strip_prefix("?? ")
        .and_then(|path| path.split_once('/'))
    else {
        return false;
    };
    let generated = name
        .strip_prefix(".wsp-fetch-")
        .is_some_and(|id| id.len() == 6 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    generated
        && fs::read_dir(dir.join(name)).is_ok_and(|mut entries| {
            entries.all(|entry| {
                entry.is_ok_and(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    let name = name.strip_suffix(".lock").unwrap_or(&name);
                    // Git writes `shallow` through a `shallow_XXXXXX` file.
                    GIT_ENTRIES.contains(&name) || name.starts_with("shallow_")
                })
            })
        })
}

/// Paths of modified and untracked files, regardless of the user's `status.*`
/// settings.
///
/// [`changed_files`] honours `status.showUntrackedFiles=no`, which leaves
/// untracked files out. Use this one before deleting the files.
pub(crate) fn uncommitted_paths(dir: &Path) -> Result<Vec<String>> {
    let out = run(
        Some(dir),
        &["status", "--porcelain", "--untracked-files=normal"],
    )?;
    Ok(out
        .lines()
        .filter(|line| !is_in_legacy_fetch_stage(dir, line))
        .map(|line| {
            // `run` trims its output, so the first line can lack the leading
            // space of its status code. A path that starts with one is quoted.
            line.trim_start()
                .split_once(' ')
                .map_or(line, |(_, path)| path.trim_start())
                .to_string()
        })
        .collect())
}

/// List top-level file names in a tree-ish (e.g., HEAD) of a bare repo.
pub fn ls_tree_names(git_dir: &Path, rev: &str) -> Result<Vec<String>> {
    let out = run(Some(git_dir), &["ls-tree", "--name-only", rev])?;
    if out.is_empty() {
        Ok(vec![])
    } else {
        Ok(out.lines().map(|l| l.to_string()).collect())
    }
}

/// Extract file content from a bare repo at a given revision and path.
pub fn show_file(git_dir: &Path, rev: &str, path: &str) -> Result<Vec<u8>> {
    let spec = format!("{}:{}", rev, path);
    let mut cmd = git_command()?;
    cmd.args(["show", &spec]);
    cmd.current_dir(git_dir);
    let output = inherited_output(&mut cmd)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("git show {} (in {}): {}", spec, git_dir.display(), stderr);
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    #[test]
    fn clone_label_names_a_local_repo_without_its_hash() {
        assert_eq!(
            super::clone_label(&["clone", "--bare", "/srv/git/demo.git", "/tmp/dest"]),
            "Cloning demo (local)"
        );
        assert_eq!(
            super::clone_label(&[
                "clone",
                "--bare",
                "git@test.local:acme/api.git",
                "/tmp/dest"
            ]),
            "Cloning test.local/acme/api"
        );
    }

    use super::*;

    #[test]
    fn incomplete_diagnostic_urls_never_flush_userinfo() {
        let cases = [
            ("Password: ", "Password: "),
            ("warning: https://user:secret", "warning: [URL pending]"),
            (
                "warning: https://user:secret@host/path",
                "warning: [URL pending]",
            ),
            ("https://us", "[URL pending]"),
        ];
        for (input, expected) in cases {
            assert_eq!(partial_diagnostic(input), expected);
        }
    }

    #[test]
    fn measured_transfer_keeps_counts_bytes_and_rate() {
        let parsed =
            parse_git_progress("remote: Receiving objects: 42% (42/100), 1.00 MiB | 2.00 MiB/s")
                .unwrap();
        let rendered = render_progress(&parsed);
        for detail in ["42%", "(42/100)", "1.00 MiB", "2.00 MiB/s"] {
            assert!(rendered.contains(detail), "missing {detail} in {rendered}");
        }
        assert_eq!(
            render_progress(
                &parse_git_progress("remote: Enumerating objects: 123, done.").unwrap()
            ),
            "Enumerating objects: 123, done."
        );
    }

    // The subprocess is the same Rust test executable, with a deliberately
    // large three-stream exchange. No scheduling or elapsed-time assertions
    // are involved; success requires drainage while input is being fed.
    #[test]
    fn capture_fixture_child() {
        if std::env::var_os("WSP_CAPTURE_FIXTURE_CHILD").is_none() {
            return;
        }
        use std::io::Write;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut stderr = io::stderr().lock();
                for _ in 0..16384 {
                    stderr
                        .write_all(
                            b"remote: Receiving objects: 42% (42/100), 1.00 MiB | 2.00 MiB/s\r",
                        )
                        .unwrap();
                }
                stderr
                    .write_all("warning: unicode 界\n".as_bytes())
                    .unwrap();
            });
            let mut input = Vec::new();
            io::stdin().read_to_end(&mut input).unwrap();
            let mut stdout = io::stdout().lock();
            stdout.write_all(b"CAPTURE-BEGIN\n").unwrap();
            stdout.write_all(&input).unwrap();
            stdout.write_all(b"\nCAPTURE-END\n").unwrap();
        });
    }

    #[test]
    fn capture_drains_progress_while_feeding_required_input() {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "git::tests::capture_fixture_child",
                "--nocapture",
            ])
            .env("WSP_CAPTURE_FIXTURE_CHILD", "1")
            .stdin(Stdio::piped());
        let display = progress::Progress::start("Capture fixture");
        let bytes = vec![b'x'; 1024 * 1024];
        let mut source = io::Cursor::new(&bytes);
        let output = capture_with_progress(
            &mut command,
            &display.reporter(),
            "Capture fixture",
            Some(&mut source),
            true,
        )
        .unwrap();
        assert!(output.status.success());
        let marker = b"CAPTURE-BEGIN\n";
        let start = output
            .stdout
            .windows(marker.len())
            .position(|value| value == marker)
            .expect("captured stdout must retain the fixture marker and input bytes")
            + marker.len();
        assert_eq!(&output.stdout[start..start + bytes.len()], bytes.as_slice());
        assert!(String::from_utf8_lossy(&output.stderr).contains("warning: unicode 界"));
        assert!(
            output.stderr.len() > 512 * 1024,
            "fixture must exceed pipe capacity"
        );
    }

    #[test]
    fn parses_git_progress_lines() {
        let cases = [
            (
                "Receiving objects:  42% (42/100), 1.00 MiB | 2.00 MiB/s\r",
                Some(GitProgress {
                    phase: "Receiving objects",
                    percent: Some(42),
                    detail: "(42/100), 1.00 MiB | 2.00 MiB/s",
                }),
            ),
            (
                "remote: Compressing objects: 100% (10/10), done.",
                Some(GitProgress {
                    phase: "Compressing objects",
                    percent: Some(100),
                    detail: "(10/10), done.",
                }),
            ),
            (
                "Enumerating objects: 123, done.",
                Some(GitProgress {
                    phase: "Enumerating objects",
                    percent: None,
                    detail: "123, done.",
                }),
            ),
            ("fatal: unable to access repository", None),
            ("warning: 50% disk capacity reached", None),
            ("remote: warning: 50% https://alice:secret", None),
            ("Receiving objects: 101% (101/100)", None),
        ];

        for (line, expected) in cases {
            assert_eq!(parse_git_progress(line), expected, "line: {line:?}");
        }
    }

    #[test]
    fn native_progress_fraction_uses_only_git_percentage() {
        let cases = [
            (
                Some(0),
                Some(progress::Fraction {
                    completed: 0,
                    total: 100,
                }),
            ),
            (
                Some(42),
                Some(progress::Fraction {
                    completed: 42,
                    total: 100,
                }),
            ),
            (
                Some(100),
                Some(progress::Fraction {
                    completed: 100,
                    total: 100,
                }),
            ),
            (None, None),
        ];
        for (percent, expected) in cases {
            let value = GitProgress {
                phase: "Receiving objects",
                percent,
                detail: "(999/1000), 80 MiB | 99 MiB/s",
            };
            assert_eq!(
                value.fraction().map(|f| (f.completed, f.total)),
                expected.map(|f| (f.completed, f.total)),
                "native percentage: {percent:?}"
            );
        }
    }

    #[test]
    fn renders_native_progress_details() {
        let cases = [
            (0, "Receiving objects: 0%"),
            (42, "Receiving objects: 42%"),
            (100, "Receiving objects: 100%"),
        ];

        for (percent, expected) in cases {
            assert_eq!(
                render_progress(&GitProgress {
                    phase: "Receiving objects",
                    percent: Some(percent),
                    detail: "",
                }),
                expected
            );
        }
    }

    #[test]
    fn ordinary_git_commands_honor_an_explicit_global_config() {
        let temp = tempfile::tempdir().unwrap();
        let global = temp.path().join("gitconfig");
        fs::write(&global, "[wsp-test]\n\tmarker = visible\n").unwrap();

        assert_eq!(
            run_with_env(
                None,
                &["config", "--global", "--get", "wsp-test.marker"],
                &[("GIT_CONFIG_GLOBAL", global.to_str().unwrap())],
            )
            .unwrap(),
            "visible"
        );
    }
    use crate::testutil::{local_commit, setup_clone_repo};
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command as StdCommand;

    /// Creates a bare repo with a single commit on main, plus a source repo.
    /// Returns (bare_dir, source_dir, TempDir handles to keep alive).
    fn setup_bare_repo() -> (PathBuf, PathBuf, tempfile::TempDir, tempfile::TempDir) {
        let source_tmp = tempfile::tempdir().unwrap();
        let source = source_tmp.path().to_path_buf();
        for args in &[
            vec!["git", "init", "--initial-branch=main"],
            vec!["git", "config", "user.email", "test@test.com"],
            vec!["git", "config", "user.name", "Test"],
            vec!["git", "config", "commit.gpgsign", "false"],
            vec!["git", "commit", "--allow-empty", "-m", "initial"],
        ] {
            let out = StdCommand::new(args[0])
                .args(&args[1..])
                .current_dir(&source)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{:?}: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }

        let bare_tmp = tempfile::tempdir().unwrap();
        let bare = bare_tmp.path().join("repo.git");
        clone_bare(source.to_str().unwrap(), &bare).unwrap();
        configure_fetch_refspec(&bare).unwrap();
        fetch(&bare, true).unwrap();

        // Set symbolic HEAD so default_branch works
        let out = StdCommand::new("git")
            .args([
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ])
            .current_dir(&bare)
            .output()
            .unwrap();
        assert!(out.status.success());

        (bare, source, bare_tmp, source_tmp)
    }

    #[cfg(unix)]
    #[test]
    fn local_clone_copies_objects_when_hardlinks_are_unsupported() {
        use std::os::unix::fs::MetadataExt;

        let (bare, _source, _bt, _st) = setup_bare_repo();
        let clone_tmp = tempfile::tempdir().unwrap();
        let clone = clone_tmp.path().join("clone");

        clone_local_with_probe(&bare, &clone, |_, _| {
            Ok(Hardlinks::Unsupported(io::Error::from_raw_os_error(18)))
        })
        .unwrap();

        let head = run(Some(&bare), &["rev-parse", "HEAD"]).unwrap();
        let object = Path::new("objects").join(&head[..2]).join(&head[2..]);
        let mirror_meta = fs::metadata(bare.join(&object)).unwrap();
        let clone_meta = fs::metadata(clone.join(".git").join(&object)).unwrap();
        assert_ne!(
            (mirror_meta.dev(), mirror_meta.ino()),
            (clone_meta.dev(), clone_meta.ino()),
            "clone object should be a copy, not a hardlink"
        );
    }

    /// Creates a commit on a branch in the source repo with a unique file change.
    fn commit_on_branch(dir: &Path, branch: &str, file: &str) {
        for args in &[
            vec!["git", "checkout", "-B", branch],
            vec!["git", "config", "user.email", "test@test.com"],
            vec!["git", "config", "user.name", "Test"],
            vec!["git", "config", "commit.gpgsign", "false"],
        ] {
            let out = StdCommand::new(args[0])
                .args(&args[1..])
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{:?}: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::fs::write(dir.join(file), file).unwrap();
        let out = StdCommand::new("git")
            .args(["add", file])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let out = StdCommand::new("git")
            .args(["commit", "-m", &format!("add {}", file)])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "commit: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Simulates a squash-merge of `branch` into `target` on the source repo.
    fn squash_merge(dir: &Path, branch: &str, target: &str) {
        for args in &[
            vec!["git", "checkout", target],
            vec!["git", "merge", "--squash", branch],
            vec!["git", "commit", "-m", &format!("squash-merge {}", branch)],
        ] {
            let out = StdCommand::new(args[0])
                .args(&args[1..])
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{:?}: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn test_branch_is_squash_merged() {
        let (bare, source, _bt, _st) = setup_bare_repo();

        // Create a feature branch with a commit, then squash-merge it
        commit_on_branch(&source, "feature", "feat.txt");
        squash_merge(&source, "feature", "main");

        // Fetch into bare so it has the updated refs
        fetch(&bare, true).unwrap();

        let result = branch_is_squash_merged(&bare, "origin/feature", "origin/main").unwrap();
        assert!(result, "squash-merged branch should be detected");
    }

    #[test]
    fn test_branch_is_squash_merged_false() {
        let (bare, source, _bt, _st) = setup_bare_repo();

        // Create a feature branch with a commit but don't merge it
        commit_on_branch(&source, "unmerged", "unmerged.txt");

        fetch(&bare, true).unwrap();

        let result = branch_is_squash_merged(&bare, "origin/unmerged", "origin/main").unwrap();
        assert!(
            !result,
            "unmerged branch should not be detected as squash-merged"
        );
    }

    #[test]
    fn test_remote_branch_exists() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        commit_on_branch(&source, "exists-branch", "e.txt");
        fetch(&bare, true).unwrap();

        assert!(remote_branch_exists(&bare, "exists-branch"));
    }

    #[test]
    fn test_remote_branch_not_exists() {
        let (bare, _source, _bt, _st) = setup_bare_repo();
        assert!(!remote_branch_exists(&bare, "no-such-branch"));
    }

    #[test]
    fn test_branch_safety_variants() {
        let (bare, source, _bt, _st) = setup_bare_repo();

        // Create branches on source for each scenario
        // 1. Regular merged branch
        commit_on_branch(&source, "merged-br", "m.txt");
        let out = StdCommand::new("git")
            .args(["checkout", "main"])
            .current_dir(&source)
            .output()
            .unwrap();
        assert!(out.status.success());
        let out = StdCommand::new("git")
            .args(["merge", "merged-br"])
            .current_dir(&source)
            .output()
            .unwrap();
        assert!(out.status.success());

        // 2. Squash-merged branch
        commit_on_branch(&source, "squash-br", "s.txt");
        squash_merge(&source, "squash-br", "main");

        // 3. Pushed but unmerged branch (exists on remote but not merged)
        commit_on_branch(&source, "pushed-br", "p.txt");
        let out = StdCommand::new("git")
            .args(["checkout", "main"])
            .current_dir(&source)
            .output()
            .unwrap();
        assert!(out.status.success());

        // Fetch everything into bare — creates refs/remotes/origin/* for all branches
        fetch(&bare, true).unwrap();

        // Ensure local branches (refs/heads/*) mirror the remote tracking refs.
        // This simulates what workspace clones do: the workspace branch is a
        // local branch that may or may not have a corresponding origin/<branch>.
        // Use update-ref since the fetch refspec may have already created them.
        for name in &["merged-br", "squash-br", "pushed-br"] {
            let sha = run(Some(&bare), &["rev-parse", &format!("origin/{}", name)]).unwrap();
            run(
                Some(&bare),
                &["update-ref", &format!("refs/heads/{}", name), &sha],
            )
            .unwrap();
        }

        // 4. Unmerged local-only branch (no remote ref)
        let main_sha = run(Some(&bare), &["rev-parse", "origin/main"]).unwrap();
        run(Some(&bare), &["branch", "local-only", &main_sha]).unwrap();
        // Add a commit to make it diverge
        let tree = run(Some(&bare), &["rev-parse", "local-only^{tree}"]).unwrap();
        let env = [
            ("GIT_AUTHOR_NAME", "wsp"),
            ("GIT_AUTHOR_EMAIL", "wsp@localhost"),
            ("GIT_COMMITTER_NAME", "wsp"),
            ("GIT_COMMITTER_EMAIL", "wsp@localhost"),
        ];
        let new_commit = run_with_env(
            Some(&bare),
            &["commit-tree", &tree, "-p", "local-only", "-m", "diverge"],
            &env,
        )
        .unwrap();
        run(
            Some(&bare),
            &["update-ref", "refs/heads/local-only", &new_commit],
        )
        .unwrap();

        // All cases use local branch names (refs/heads/*), matching real workspace usage
        let cases = vec![
            ("merged-br", "origin/main", BranchSafety::Merged),
            ("squash-br", "origin/main", BranchSafety::SquashMerged),
            ("pushed-br", "origin/main", BranchSafety::PushedToRemote),
            ("local-only", "origin/main", BranchSafety::Unmerged),
        ];

        for (branch, target, expected) in cases {
            let result = branch_safety(&bare, branch, target);
            assert_eq!(
                result, expected,
                "branch_safety({}, {}) = {:?}, want {:?}",
                branch, target, result, expected
            );
        }
    }

    #[test]
    fn test_is_content_merged_after_squash_merge() {
        let (bare, source, _bt, _st) = setup_bare_repo();

        commit_on_branch(&source, "feature", "feat.txt");
        squash_merge(&source, "feature", "main");
        fetch(&bare, true).unwrap();

        let result = is_content_merged(&bare, "origin/feature", "origin/main").unwrap();
        assert!(result, "squash-merged branch should be content-merged");
    }

    #[test]
    fn test_is_content_merged_false_for_non_ascii_file_name() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        commit_on_branch(&source, "unmerged", "é.txt");
        fetch(&bare, true).unwrap();

        // The bug only shows when Git quotes the name, which is the default.
        // Clear any setting that turns quoting off, so the check is real everywhere.
        let quoted = StdCommand::new("git")
            .args(["diff", "--name-only", "origin/main", "origin/unmerged"])
            .current_dir(&bare)
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&quoted.stdout).trim(),
            r#""\303\251.txt""#,
            "Git did not quote the file name, so this test cannot see the bug"
        );

        let result = is_content_merged(&bare, "origin/unmerged", "origin/main").unwrap();
        assert!(!result, "unmerged branch judged content-merged");

        squash_merge(&source, "unmerged", "main");
        fetch(&bare, true).unwrap();
        let result = is_content_merged(&bare, "origin/unmerged", "origin/main").unwrap();
        assert!(result, "squash-merged branch not recognised");
    }

    #[test]
    fn test_is_content_merged_false_for_unmerged() {
        let (bare, source, _bt, _st) = setup_bare_repo();

        commit_on_branch(&source, "unmerged", "unmerged.txt");
        fetch(&bare, true).unwrap();

        let result = is_content_merged(&bare, "origin/unmerged", "origin/main").unwrap();
        assert!(!result, "unmerged branch should not be content-merged");
    }

    #[test]
    fn test_is_content_merged_with_diverged_main() {
        let (bare, source, _bt, _st) = setup_bare_repo();

        // Create feature branch
        commit_on_branch(&source, "feature", "feat.txt");

        // Add diverging commits to main (different files)
        let out = StdCommand::new("git")
            .args(["checkout", "main"])
            .current_dir(&source)
            .output()
            .unwrap();
        assert!(out.status.success());
        std::fs::write(source.join("other.txt"), "other content").unwrap();
        for args in &[
            vec!["git", "add", "other.txt"],
            vec!["git", "commit", "-m", "diverge main"],
        ] {
            let out = StdCommand::new(args[0])
                .args(&args[1..])
                .current_dir(&source)
                .output()
                .unwrap();
            assert!(out.status.success());
        }

        // Squash-merge feature into main
        squash_merge(&source, "feature", "main");
        fetch(&bare, true).unwrap();

        // cherry/patch-id may fail here, but content-based detection should work
        let result = is_content_merged(&bare, "origin/feature", "origin/main").unwrap();
        assert!(
            result,
            "squash-merged branch should be content-merged even with diverged main"
        );
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = StdCommand::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Ten lines in `f.txt`, committed on main; the file the next tests edit.
    fn commit_ten_lines(source: &Path) {
        let body: String = (1..=10).map(|n| format!("line {n}\n")).collect();
        std::fs::write(source.join("f.txt"), body).unwrap();
        git_ok(source, &["add", "f.txt"]);
        git_ok(source, &["commit", "-m", "ten lines"]);
    }

    /// Replace one line of `f.txt` and commit it on the current branch.
    fn edit_line(dir: &Path, n: usize, text: &str) {
        let path = dir.join("f.txt");
        let mut lines: Vec<String> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        lines[n - 1] = text.to_string();
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        git_ok(dir, &["commit", "-am", &format!("line {n}: {text}")]);
    }

    /// `feature` edits line 4; main edits line 6 first, then squash-merges
    /// `feature`. The squash commit's patch carries line 6's new text as
    /// context, so it no longer matches the branch's patch, and the files differ
    /// for a reason unrelated to the branch.
    fn squash_merged_after_main_moved_on(source: &Path) {
        commit_ten_lines(source);
        git_ok(source, &["checkout", "-b", "feature"]);
        edit_line(source, 4, "feature change");
        git_ok(source, &["checkout", "main"]);
        edit_line(source, 6, "main change");
        squash_merge(source, "feature", "main");
    }

    #[test]
    fn test_merge_adds_nothing_after_squash_when_main_moved_on() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        squash_merged_after_main_moved_on(&source);
        fetch(&bare, true).unwrap();

        // The earlier checks cannot see this; if they ever can, this test no
        // longer shows what the new check is for.
        assert!(!branch_is_squash_merged(&bare, "origin/feature", "origin/main").unwrap());
        assert!(!is_content_merged(&bare, "origin/feature", "origin/main").unwrap());

        assert!(merge_adds_nothing(&bare, "origin/feature", "origin/main").unwrap());
        assert_eq!(
            branch_safety(&bare, "origin/feature", "origin/main"),
            BranchSafety::SquashMerged
        );
    }

    #[test]
    fn test_merge_adds_nothing_false_when_branch_has_unmerged_change() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        commit_ten_lines(&source);
        git_ok(&source, &["checkout", "-b", "feature"]);
        edit_line(&source, 4, "feature change");
        git_ok(&source, &["checkout", "main"]);
        edit_line(&source, 6, "main change");
        fetch(&bare, true).unwrap();

        // Merges cleanly, but the result differs from main: not merged.
        assert!(!merge_adds_nothing(&bare, "origin/feature", "origin/main").unwrap());
        assert_ne!(
            branch_safety(&bare, "origin/feature", "origin/main"),
            BranchSafety::SquashMerged
        );
    }

    #[test]
    fn test_merge_adds_nothing_false_when_merge_conflicts() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        commit_ten_lines(&source);
        git_ok(&source, &["checkout", "-b", "feature"]);
        edit_line(&source, 4, "feature change");
        git_ok(&source, &["checkout", "main"]);
        edit_line(&source, 4, "main change");
        fetch(&bare, true).unwrap();

        assert!(!merge_adds_nothing(&bare, "origin/feature", "origin/main").unwrap());
    }

    #[test]
    fn test_merge_adds_nothing_false_for_branch_with_no_file_changes() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        git_ok(&source, &["checkout", "-b", "feature"]);
        git_ok(&source, &["commit", "--allow-empty", "-m", "empty"]);
        git_ok(&source, &["checkout", "main"]);
        fetch(&bare, true).unwrap();

        // Merging it changes nothing, but that is not evidence it was merged.
        assert!(!merge_adds_nothing(&bare, "origin/feature", "origin/main").unwrap());
    }

    #[test]
    fn test_merge_adds_nothing_false_for_unrelated_histories() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        git_ok(&source, &["checkout", "--orphan", "island"]);
        std::fs::write(source.join("island.txt"), "island").unwrap();
        git_ok(&source, &["add", "island.txt"]);
        git_ok(&source, &["commit", "-m", "island"]);
        fetch(&bare, true).unwrap();

        assert!(!merge_adds_nothing(&bare, "origin/island", "origin/main").unwrap());
    }

    /// Add a commit to the source repo on the given branch and fetch it in the clone.
    fn advance_origin(source: &Path, clone: &Path, branch: &str, file: &str, content: &str) {
        let out = StdCommand::new("git")
            .args(["checkout", branch])
            .current_dir(source)
            .output()
            .unwrap();
        assert!(out.status.success());
        std::fs::write(source.join(file), content).unwrap();
        for args in &[
            vec!["git", "add", file],
            vec!["git", "commit", "-m", &format!("add {}", file)],
        ] {
            let out = StdCommand::new(args[0])
                .args(&args[1..])
                .current_dir(source)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{:?}: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        fetch_remote(clone, "origin", false).unwrap();
    }

    #[test]
    fn fetch_reuses_a_partial_clones_cached_history() {
        let (_bare, source, _bt, _st) = setup_bare_repo();
        fs::write(source.join("old.txt"), "old data").unwrap();
        run(Some(&source), &["add", "old.txt"]).unwrap();
        run(Some(&source), &["commit", "-m", "cached commit"]).unwrap();
        run(Some(&source), &["config", "uploadpack.allowFilter", "true"]).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("partial");
        run(
            None,
            &[
                "clone",
                "--filter=blob:none",
                "--no-checkout",
                url::Url::from_file_path(source.canonicalize().unwrap())
                    .unwrap()
                    .as_str(),
                path_str(&target).unwrap(),
            ],
        )
        .unwrap();
        let cached_blob = run(Some(&source), &["rev-parse", "HEAD:old.txt"]).unwrap();
        let config = run(Some(&target), &["config", "--local", "--list"]).unwrap();
        assert!(
            run_with_env(
                Some(&target),
                &["cat-file", "-e", &cached_blob],
                &[("GIT_NO_LAZY_FETCH", "1")]
            )
            .is_err(),
            "fixture must lack the promised blob"
        );
        fs::write(source.join("new.txt"), "new data").unwrap();
        run(Some(&source), &["add", "new.txt"]).unwrap();
        run(Some(&source), &["commit", "-m", "latest"]).unwrap();
        fetch_remote(&target, "origin", true).unwrap();
        assert_eq!(
            run(Some(&target), &["rev-parse", "origin/main"]).unwrap(),
            run(Some(&source), &["rev-parse", "HEAD"]).unwrap()
        );
        assert_eq!(
            run_with_env(
                Some(&target),
                &["show", "origin/main:new.txt"],
                &[("GIT_NO_LAZY_FETCH", "1")]
            )
            .unwrap(),
            "new data"
        );
        assert!(
            run_with_env(
                Some(&target),
                &["cat-file", "-e", &cached_blob],
                &[("GIT_NO_LAZY_FETCH", "1")]
            )
            .is_err(),
            "fetch must preserve partial history"
        );
        assert_eq!(
            run(Some(&target), &["config", "--local", "--list"]).unwrap(),
            config
        );
        run_with_env(
            Some(&target),
            &["fsck", "--full"],
            &[("GIT_NO_LAZY_FETCH", "1")],
        )
        .unwrap();
    }

    #[test]
    fn fetch_reuses_a_shallow_clones_cached_history() {
        let (_bare, source, _bt, _st) = setup_bare_repo();
        run(Some(&source), &["commit", "--allow-empty", "-m", "next"]).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("shallow");
        run(
            None,
            &[
                "clone",
                "--depth=1",
                url::Url::from_file_path(source.canonicalize().unwrap())
                    .unwrap()
                    .as_str(),
                path_str(&target).unwrap(),
            ],
        )
        .unwrap();
        run(Some(&source), &["commit", "--allow-empty", "-m", "latest"]).unwrap();
        fetch_remote(&target, "origin", true).unwrap();
        assert_eq!(
            run(Some(&target), &["rev-parse", "origin/main"]).unwrap(),
            run(Some(&source), &["rev-parse", "HEAD"]).unwrap()
        );
        run(Some(&target), &["fsck", "--full"]).unwrap();
    }

    #[test]
    fn fetch_reuses_cached_history_without_duplicate_packs() {
        let (bare, source, _bt, _st) = setup_bare_repo();
        #[cfg(unix)]
        let bare = {
            let quoted = bare.with_file_name("cache \"quoted\"\twith\nnewlines.git");
            fs::rename(&bare, &quoted).unwrap();
            quoted
        };
        fs::write(source.join("cached.txt"), "cached payload\n".repeat(1000)).unwrap();
        run(Some(&source), &["add", "cached.txt"]).unwrap();
        run(Some(&source), &["commit", "-m", "cached history"]).unwrap();
        fetch(&bare, true).unwrap();
        let cached_blob = run(Some(&source), &["rev-parse", "HEAD:cached.txt"]).unwrap();
        fs::write(source.join("new.txt"), "new payload\n".repeat(1000)).unwrap();
        run(Some(&source), &["add", "new.txt"]).unwrap();
        run(Some(&source), &["commit", "-m", "incremental update"]).unwrap();
        fetch(&bare, true).unwrap();
        assert_eq!(
            run(Some(&bare), &["rev-parse", "refs/heads/main"]).unwrap(),
            run(Some(&source), &["rev-parse", "HEAD"]).unwrap()
        );
        let packs = || {
            let mut paths: Vec<_> = fs::read_dir(bare.join("objects/pack"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "idx"))
                .collect();
            paths.sort();
            paths
        };
        let before = packs();
        let copies = before
            .iter()
            .map(|path| {
                run(Some(&bare), &["verify-pack", "-v", path_str(path).unwrap()])
                    .unwrap()
                    .lines()
                    .filter(|line| line.starts_with(&cached_blob))
                    .count()
            })
            .sum::<usize>();
        assert_eq!(copies, 1, "incremental fetch repacked cached history");
        fetch(&bare, true).unwrap();
        assert_eq!(
            packs(),
            before,
            "unchanged fetch created another object pack"
        );
        run(Some(&bare), &["fsck", "--full"]).unwrap();
    }

    #[test]
    fn fetch_porcelain_preserves_canonical_names_and_rejects_invalid_records() {
        for width in [40, 64] {
            let old = "0".repeat(width);
            let new = "a".repeat(width);
            for flag in ["*", " ", "+", "=", "t"] {
                let line = format!(
                    "{flag} {old} {new} refs/heads/kern/exec-race\n* {old} {new} refs/heads/HEAD"
                );
                let refs = fetched_refs(&line, &["refs/heads/"]).unwrap();
                assert_eq!(refs["refs/heads/kern/exec-race"], new);
                assert_eq!(refs.len(), 1);
            }
            for line in [
                format!("* {old} {new} refs/notes/outside"),
                format!("* {old} invalid refs/heads/main"),
                format!("- {new} {old} refs/heads/main"),
                format!("! {old} {new} refs/heads/main"),
                format!("* {old} {new} refs/heads/main extra"),
                format!("* {old}"),
            ] {
                assert!(
                    fetched_refs(&line, &["refs/heads/"]).is_err(),
                    "accepted {line:?}"
                );
            }
        }
    }

    /// Packed refs preserve both directory spellings even on case-insensitive
    /// filesystems. Keep the source packed so the transport advertises the
    /// same canonical names on every platform.
    fn set_case_mixed_branches(source: &Path, lower_oid: &str, stale: bool) {
        let main = run(Some(source), &["rev-parse", "main"]).unwrap();
        run(Some(source), &["pack-refs", "--all", "--prune"]).unwrap();
        let mut refs = std::collections::BTreeMap::from([
            ("refs/heads/Kern/entrypoint-prd", main.as_str()),
            ("refs/heads/kern/exec-race", lower_oid),
            ("refs/heads/main", main.as_str()),
        ]);
        if stale {
            refs.insert("refs/heads/kern/stale", lower_oid);
        }
        let mut packed = String::from("# pack-refs with: peeled fully-peeled sorted\n");
        for (name, oid) in refs {
            packed.push_str(&format!("{oid} {name}\n"));
        }
        fs::write(source.join(".git/packed-refs"), packed).unwrap();
    }

    #[test]
    fn fetch_preserves_case_mixed_branch_directories() {
        let (_bare, source, _bt, _st) = setup_bare_repo();
        let initial = run(Some(&source), &["rev-parse", "main"]).unwrap();
        set_case_mixed_branches(&source, &initial, true);

        for mirror in [true, false] {
            let target_tmp = tempfile::tempdir().unwrap();
            let target = target_tmp.path().join("repo");
            if mirror {
                clone_bare(source.to_str().unwrap(), &target).unwrap();
                configure_fetch_refspec(&target).unwrap();
            } else {
                clone_direct(source.to_str().unwrap(), &target).unwrap();
                run(Some(&target), &["checkout", "-b", "local-work"]).unwrap();
                local_commit(&target, "local-only.txt", "unpublished work");
            }
            let head = run(Some(&target), &["rev-parse", "HEAD"]).unwrap();
            run(Some(&target), &["tag", "local-tag", &initial]).unwrap();
            let refresh = || {
                if mirror {
                    fetch(&target, true)
                } else {
                    fetch_remote(&target, "origin", true)
                }
                .unwrap_or_else(|error| panic!("case-mixed fetch (mirror={mirror}): {error:#}"));
            };
            refresh();
            local_commit(
                &source,
                &format!("upstream-{mirror}.txt"),
                "updated upstream",
            );
            let advanced = run(Some(&source), &["rev-parse", "main"]).unwrap();
            set_case_mixed_branches(&source, &advanced, false);
            let lock_root = if mirror {
                target.clone()
            } else {
                target.join(".git")
            };
            let lock_prefix = if mirror {
                "refs/heads/"
            } else {
                "refs/remotes/origin/"
            };
            let lock = lock_root.join(format!("{lock_prefix}kern/exec-race.lock"));
            fs::create_dir_all(lock.parent().unwrap()).unwrap();
            fs::write(&lock, "another ref writer").unwrap();
            let failed = if mirror {
                fetch(&target, true)
            } else {
                fetch_remote(&target, "origin", true)
            }
            .unwrap_err();
            assert!(failed.to_string().contains("cannot lock ref"), "{failed:#}");
            fs::remove_file(lock).unwrap();
            // A partial case-alias import must be safe to retry once an
            // independent Git writer releases its ref lock.
            // Repeating after a branch advance also exercises loose-ref aliases
            // in the destination, rather than only its initial packed refs.
            for _ in 0..2 {
                refresh();
                for prefix in if mirror {
                    vec!["refs/heads/", "refs/remotes/origin/"]
                } else {
                    vec!["refs/remotes/origin/"]
                } {
                    let refs = tracking_refs(&target, prefix).unwrap();
                    assert!(refs.contains_key(&format!("{prefix}Kern/entrypoint-prd")));
                    assert!(refs.contains_key(&format!("{prefix}kern/exec-race")));
                    assert!(!refs.contains_key(&format!("{prefix}Kern/exec-race")));
                    for branch in ["Kern/entrypoint-prd", "kern/exec-race"] {
                        assert_eq!(
                            run(Some(&target), &["rev-parse", &format!("{prefix}{branch}")])
                                .unwrap(),
                            advanced,
                            "wrong fetched commit for {prefix}{branch}"
                        );
                    }
                    assert!(
                        !exact_ref_exists(&target, &format!("{prefix}kern/stale")).unwrap(),
                        "deleted upstream branch must be pruned"
                    );
                }
                assert_eq!(
                    run(Some(&target), &["rev-parse", "local-tag"]).unwrap(),
                    initial
                );
                if !mirror {
                    assert_eq!(run(Some(&target), &["rev-parse", "HEAD"]).unwrap(), head);
                    assert_eq!(
                        fs::read_to_string(target.join("local-only.txt")).unwrap(),
                        "unpublished work"
                    );
                    assert_eq!(run(Some(&target), &["status", "--porcelain"]).unwrap(), "");
                }
            }
            // Reset the advertised fixture for the next transport variant.
            set_case_mixed_branches(&source, &initial, true);
        }
    }

    #[test]
    fn fetch_remote_rejects_a_refspec_that_writes_local_branches() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        run(
            Some(&clone),
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/heads/*",
            ],
        )
        .unwrap();

        let error = fetch_remote(&clone, "origin", true).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("writes outside refs/remotes/origin/")
        );
    }

    #[test]
    fn fetch_remote_at_url_uses_the_captured_url_not_remote_configuration() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let captured = remote_get_url(&clone, "origin").unwrap();
        run(
            Some(&clone),
            &[
                "remote",
                "set-url",
                "origin",
                "https://invalid.example/replaced.git",
            ],
        )
        .unwrap();

        fetch_remote_at_url(&clone, "origin", &captured, false).unwrap();
    }

    #[test]
    fn fetch_remote_at_url_honors_an_insteadof_rule_added_after_capture() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let captured = remote_get_url(&clone, "origin").unwrap();

        let missing = format!("file://{}", clone.join("missing-rewrite").display());
        // Git may select a transport through a local rewrite, while the
        // caller's captured URL remains the value stored in the clone.
        run(
            Some(&clone),
            &["config", &format!("url.{missing}.insteadOf"), &captured],
        )
        .unwrap();

        assert!(fetch_remote_at_url(&clone, "origin", &captured, false).is_err());
        assert_eq!(
            remote_get_configured_url(&clone, "origin").unwrap(),
            captured
        );
    }

    #[test]
    fn a_new_fetch_reclaims_only_stages_no_process_holds() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let live = FetchStage::create(&clone).unwrap();
        // A killed process loses its lock and leaves its directory.
        let killed = FetchStage::create(&clone).unwrap().dir.keep();

        let concurrent = FetchStage::create(&clone).unwrap();
        assert!(live.path().is_dir(), "a stage in use was removed");
        assert!(killed.is_dir(), "a live stage makes the others uncertain");

        drop((live, concurrent));
        let next = FetchStage::create(&clone).unwrap();
        assert!(!killed.exists(), "an abandoned stage was not reclaimed");
        assert!(next.path().is_dir());
        assert!(clone.join(".git/HEAD").exists());
    }

    #[test]
    fn a_linked_worktree_stages_its_fetch_in_the_shared_git_directory() {
        let (clone, source, _ct, _st) = setup_clone_repo();
        let parent = tempfile::tempdir().unwrap();
        let worktree = parent.path().join("linked");
        git_ok(
            &clone,
            &["worktree", "add", worktree.to_str().unwrap(), "-b", "side"],
        );

        let stage = FetchStage::create(&worktree).unwrap();
        assert_eq!(
            stage.path().parent().unwrap().canonicalize().unwrap(),
            clone.join(".git").canonicalize().unwrap()
        );
        drop(stage);

        crate::testutil::local_commit(&source, "upstream.txt", "new");
        fetch_remote(&worktree, "origin", true).unwrap();
        let branch = branch_current(&source).unwrap();
        assert_eq!(
            run(Some(&worktree), &["rev-parse", &format!("origin/{branch}")]).unwrap(),
            run(Some(&source), &["rev-parse", "HEAD"]).unwrap()
        );
        assert_eq!(changed_file_count(&worktree).unwrap(), 0);
    }

    #[test]
    fn a_fetch_stage_is_labelled_with_its_repository() {
        for (stage, want) in [
            ("/ws/app/.git/wsp-fetch-AbC123", "app · Git fetch"),
            ("/mirrors/acme/app.git/wsp-fetch-AbC123", "app · Git fetch"),
            ("/ws/app", "app · Git fetch"),
        ] {
            assert_eq!(operation_label(Some(Path::new(stage)), "fetch"), want);
        }
    }

    #[test]
    fn only_a_fetch_stage_wsp_left_is_not_a_change() {
        let cases: &[(&str, &[&str], bool)] = &[
            (".wsp-fetch-AbC123", &["HEAD", "objects/x", "refs/x"], true),
            // Killed inside `git init`, or while Git replaced a file.
            (".wsp-fetch-AbC123", &["hooks/pre-commit.sample"], true),
            (
                ".wsp-fetch-AbC123",
                &["HEAD", "config.lock", "shallow_a1B2c3"],
                true,
            ),
            (".wsp-fetch-AbC123", &["HEAD", "notes.txt"], false),
            (".wsp-fetch-notes", &["HEAD"], false),
            (".wsp-fetch-AbC1234", &["HEAD"], false),
            (".wsp-fetch-ab_123", &["HEAD"], false),
            ("wsp-fetch-AbC123", &["HEAD"], false),
            ("src/.wsp-fetch-AbC123", &["HEAD"], false),
        ];
        for (name, files, is_stage) in cases {
            let (clone, _source, _ct, _st) = setup_clone_repo();
            for file in *files {
                let path = clone.join(name).join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "x").unwrap();
            }
            fs::write(clone.join("mine.txt"), "x").unwrap();
            // `all` lists every file in the stage instead of its directory.
            for untracked in ["normal", "all"] {
                run(
                    Some(&clone),
                    &["config", "status.showUntrackedFiles", untracked],
                )
                .unwrap();
                let changed = changed_files(&clone).unwrap();
                assert_eq!(
                    changed == ["?? mine.txt"],
                    *is_stage,
                    "{name} {files:?} {untracked}: {changed:?}"
                );
                assert!(changed.contains(&"?? mine.txt".to_string()));
                assert_eq!(changed_file_count(&clone).unwrap(), changed.len() as u32);
            }
        }
    }

    #[test]
    fn a_tracked_file_in_a_fetch_stage_is_still_a_change() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let head = clone.join(".wsp-fetch-AbC123/HEAD");
        fs::create_dir(head.parent().unwrap()).unwrap();
        fs::write(&head, "x").unwrap();
        git_ok(&clone, &["add", "."]);
        assert_eq!(changed_file_count(&clone).unwrap(), 1);
    }

    #[test]
    fn read_probe_does_not_refresh_the_git_index() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let index = clone.join(".git/index");
        let before = fs::read(&index).unwrap();
        let _ = changed_file_count(&clone).unwrap();
        assert_eq!(fs::read(index).unwrap(), before);
    }

    #[test]
    fn test_commit_count() {
        let (clone, source, _ct, _st) = setup_clone_repo();
        advance_origin(&source, &clone, "main", "a.txt", "a");
        advance_origin(&source, &clone, "main", "b.txt", "b");

        let count = commit_count(&clone, "HEAD", "origin/main").unwrap();
        assert_eq!(count, 2);

        // Reverse direction
        let count = commit_count(&clone, "origin/main", "HEAD").unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn test_rebase_onto_up_to_date() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        // HEAD and origin/main point to the same commit
        let result = rebase_onto(&clone, "origin/main").unwrap();
        assert_eq!(result, SyncAction::UpToDate);
    }

    #[test]
    fn test_rebase_onto_fast_forward() {
        let (clone, source, _ct, _st) = setup_clone_repo();
        advance_origin(&source, &clone, "main", "upstream.txt", "upstream");

        let result = rebase_onto(&clone, "origin/main").unwrap();
        assert_eq!(result, SyncAction::FastForward { commits: 1 });
    }

    #[test]
    fn test_rebase_onto_with_diverged_commits() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // Local commit on feature branch
        local_commit(&clone, "local.txt", "local");
        // Upstream commit on main
        advance_origin(&source, &clone, "main", "upstream.txt", "upstream");

        let result = rebase_onto(&clone, "origin/main").unwrap();
        assert_eq!(result, SyncAction::Rebased { commits: 1 });
    }

    #[test]
    fn test_rebase_onto_conflict_leaves_in_progress() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // Same file, different content → conflict
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        let result = rebase_onto(&clone, "origin/main");
        assert!(result.is_err(), "should fail with conflict");

        // Repo should be left mid-rebase (.git/rebase-merge must exist)
        let rebase_dir = clone.join(".git").join("rebase-merge");
        assert!(
            rebase_dir.exists(),
            "rebase-merge dir should exist — rebase left in progress, not aborted"
        );
        // Confirm in_progress_op detects the state
        assert!(
            matches!(in_progress_op(&clone), Some(InProgressOp::Rebase)),
            "in_progress_op should report Rebase"
        );
    }

    #[test]
    fn test_rebase_onto_head_ahead() {
        let (clone, _source, _ct, _st) = setup_clone_repo();

        // HEAD is ahead of origin/main (local commit, no upstream advance)
        local_commit(&clone, "ahead.txt", "ahead");

        let result = rebase_onto(&clone, "origin/main").unwrap();
        assert_eq!(result, SyncAction::UpToDate);
    }

    #[test]
    fn test_merge_from_up_to_date() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let result = merge_from(&clone, "origin/main").unwrap();
        assert_eq!(result, SyncAction::UpToDate);
    }

    #[test]
    fn test_merge_from_fast_forward() {
        let (clone, source, _ct, _st) = setup_clone_repo();
        advance_origin(&source, &clone, "main", "upstream.txt", "upstream");

        let result = merge_from(&clone, "origin/main").unwrap();
        assert_eq!(result, SyncAction::FastForward { commits: 1 });
    }

    #[test]
    fn test_merge_from_diverged() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        local_commit(&clone, "local.txt", "local");
        advance_origin(&source, &clone, "main", "upstream.txt", "upstream");

        let result = merge_from(&clone, "origin/main").unwrap();
        assert_eq!(result, SyncAction::Merged);
    }

    #[test]
    fn test_merge_from_conflict_leaves_in_progress() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        let result = merge_from(&clone, "origin/main");
        assert!(result.is_err(), "should fail with conflict");

        // Repo should be left mid-merge (.git/MERGE_HEAD must exist)
        let merge_head = clone.join(".git").join("MERGE_HEAD");
        assert!(
            merge_head.exists(),
            "MERGE_HEAD should exist — merge left in progress, not aborted"
        );
        // Confirm in_progress_op detects the state
        assert!(
            matches!(in_progress_op(&clone), Some(InProgressOp::Merge)),
            "in_progress_op should report Merge"
        );
    }

    #[test]
    fn test_behind_count_from() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // No upstream commits → 0 behind
        let upstream = resolve_upstream_ref(&clone);
        assert_eq!(behind_count_from(&clone, &upstream).unwrap(), 0);

        // Add 3 upstream commits, fetch → 3 behind
        for i in 0..3 {
            advance_origin(&source, &clone, "main", &format!("up{i}.txt"), "data");
        }
        assert_eq!(behind_count_from(&clone, &upstream).unwrap(), 3);

        // Add local commit → still 3 behind (and 1 ahead)
        local_commit(&clone, "local.txt", "local");
        assert_eq!(behind_count_from(&clone, &upstream).unwrap(), 3);
        assert_eq!(ahead_count_from(&clone, &upstream).unwrap(), 1);
    }

    #[test]
    fn test_in_progress_op_none() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        assert!(in_progress_op(&clone).is_none());
    }

    #[test]
    fn test_in_progress_op_rebase() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // Create conflict to leave rebase in progress
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        // Start rebase via git directly to leave the rebase in progress
        let out = StdCommand::new("git")
            .args(["rebase", "origin/main"])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(!out.status.success(), "rebase should fail with conflict");

        // Should detect rebase in progress
        let op = in_progress_op(&clone);
        assert!(matches!(op, Some(InProgressOp::Rebase)));

        // Abort and verify clean state
        abort_in_progress(&clone, &op.unwrap()).unwrap();
        assert!(in_progress_op(&clone).is_none());
    }

    #[test]
    fn test_in_progress_op_merge() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        // Start merge via git directly to leave the merge in progress
        let out = StdCommand::new("git")
            .args(["merge", "origin/main"])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(!out.status.success(), "merge should fail with conflict");

        // Should detect merge in progress
        let op = in_progress_op(&clone);
        assert!(matches!(op, Some(InProgressOp::Merge)));

        // Abort and verify clean state
        abort_in_progress(&clone, &op.unwrap()).unwrap();
        assert!(in_progress_op(&clone).is_none());
    }

    /// When UpstreamRef::Head is passed to ahead_count_from (no tracking branch
    /// and no origin/<default> could be resolved), it returns 0. This is a
    /// known false-clean result — there is no reference point to count against.
    ///
    /// The downstream branch_safety check is the real safety net: it returns
    /// Unmerged for a branch that was never pushed, blocking workspace removal
    /// even though the first-pass ahead_count check gave an all-clear.
    #[test]
    fn test_upstream_ref_head_reports_zero_ahead_but_branch_safety_blocks() {
        let (clone, _source, _ct, _st) = setup_clone_repo();

        // Create a local-only branch with a commit, then remove origin so there
        // is no remote ref at all. This is the scenario where ahead_count_from
        // falls back to 0 and workspace::remove's unwrap_or(0) gives a false-clean.
        let out = StdCommand::new("git")
            .args(["checkout", "-b", "local-only"])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(out.status.success());
        local_commit(&clone, "work.txt", "local work");
        let out = StdCommand::new("git")
            .args(["remote", "remove", "origin"])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(out.status.success());

        // Direct test: ahead_count_from returns 0 for UpstreamRef::Head
        // regardless of how many local commits exist. Documented known behavior.
        assert_eq!(
            ahead_count_from(&clone, &UpstreamRef::Head).unwrap(),
            0,
            "ahead_count_from(Head) must return 0 — no reference point available"
        );

        // With origin removed, ahead_count also errors (origin/<default> missing),
        // and workspace::remove uses unwrap_or(0) — same false-clean result.
        assert!(
            ahead_count(&clone).is_err(),
            "ahead_count must error when no remote ref is available"
        );

        // The real safety net: branch_safety returns Unmerged for a branch that
        // was never pushed. workspace::remove blocks on this even if ahead_count
        // reported 0.
        let safety = branch_safety(&clone, "local-only", "main");
        assert!(
            matches!(safety, BranchSafety::Unmerged),
            "branch_safety must return Unmerged for a never-pushed local branch"
        );
    }

    #[test]
    fn test_validate_branch_name() {
        let cases = vec![
            ("simple", "my-feature", true),
            ("with slash", "user/feature", true),
            ("dotted", "fix.bug", true),
            ("bare dot", ".", false),
            ("double dot", "..", false),
            ("leading dot", ".hidden", false),
            ("space", "bad name", false),
            ("tilde", "bad~name", false),
            ("caret", "bad^name", false),
            ("colon", "bad:name", false),
            ("at-brace", "bad@{name", false),
            ("double dot mid", "bad..name", false),
            ("trailing dot-lock", "bad.lock", false),
            ("trailing slash", "bad/", false),
        ];
        for (label, name, want_ok) in cases {
            let result = validate_branch_name(name);
            assert_eq!(result.is_ok(), want_ok, "{}: {:?}", label, result);
        }
    }

    #[test]
    fn test_list_linked_worktrees_none() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let wts = list_linked_worktrees(&clone).unwrap();
        assert!(
            wts.is_empty(),
            "fresh clone should have no linked worktrees"
        );
    }

    #[test]
    fn test_list_linked_worktrees_detects_linked() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let wt_dir = clone.parent().unwrap().join("side-work");

        // Add a linked worktree on a new branch
        let out = Command::new("git")
            .args(["worktree", "add", wt_dir.to_str().unwrap(), "-b", "side"])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git worktree add: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let wts = list_linked_worktrees(&clone).unwrap();
        assert_eq!(wts.len(), 1);
        // Canonicalize both sides: git resolves symlinks (e.g. /var → /private/var on macOS)
        assert_eq!(
            wts[0].path.canonicalize().unwrap(),
            wt_dir.canonicalize().unwrap()
        );
        assert_eq!(wts[0].branch.as_deref(), Some("side"));
        assert!(!wts[0].prunable);
    }

    #[test]
    fn test_list_linked_worktrees_marks_missing_worktree_prunable() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let wt_dir = clone.parent().unwrap().join("stale-side-work");

        let out = Command::new("git")
            .args([
                "worktree",
                "add",
                wt_dir.to_str().unwrap(),
                "-b",
                "stale-side",
            ])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git worktree add: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        fs::remove_dir_all(&wt_dir).unwrap();

        let wts = list_linked_worktrees(&clone).unwrap();
        assert_eq!(wts.len(), 1);
        assert!(wts[0].prunable);
    }

    /// Creates a commit on an orphan branch (no common ancestor with main) in the source repo.
    fn commit_on_orphan_branch(dir: &Path, branch: &str, file: &str) {
        for args in &[
            vec!["git", "checkout", "--orphan", branch],
            vec!["git", "config", "user.email", "test@test.com"],
            vec!["git", "config", "user.name", "Test"],
            vec!["git", "config", "commit.gpgsign", "false"],
        ] {
            let out = StdCommand::new(args[0])
                .args(&args[1..])
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{:?}: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        // Unstage files inherited from the previous branch
        let _ = StdCommand::new("git")
            .args(["rm", "-rf", "--cached", "."])
            .current_dir(dir)
            .output();
        std::fs::write(dir.join(file), file).unwrap();
        let out = StdCommand::new("git")
            .args(["add", file])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let out = StdCommand::new("git")
            .args(["commit", "-m", &format!("orphan: {}", file)])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "orphan commit: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn test_branch_safety_git_error_fails_closed() {
        // A non-existent ref causes git to exit 128 (fatal). branch_safety must
        // fail closed and return Unmerged rather than silently fall to PushedToRemote.
        let (bare, _source, _bt, _st) = setup_bare_repo();
        let result = branch_safety(&bare, "non-existent-branch-xyz", "origin/main");
        assert_eq!(
            result,
            BranchSafety::Unmerged,
            "git error must return Unmerged (fail-closed), not PushedToRemote"
        );
    }

    #[test]
    fn test_commits_not_on_origin_fails_when_the_commit_is_missing() {
        let (clone, _source, _tmp_clone, _tmp_source) = setup_clone_repo();
        let refname = "refs/heads/side";
        run(Some(&clone), &["branch", "side"]).unwrap();
        assert_eq!(commits_not_on_origin(&clone, refname).unwrap(), 0);

        let missing = "1234567890123456789012345678901234567890\n";
        fs::write(clone.join(".git").join(refname), missing).unwrap();
        assert!(commits_not_on_origin(&clone, refname).is_err());
    }

    #[test]
    fn test_branch_safety_orphan_pushed() {
        // An orphan branch (no common ancestor with main) that has been pushed to
        // the remote must be PushedToRemote — code is safe on the remote.
        let (bare, source, _bt, _st) = setup_bare_repo();

        commit_on_orphan_branch(&source, "orphan-feature", "orphan.txt");
        fetch(&bare, true).unwrap();

        // Create a local branch ref so branch_safety can evaluate it
        let sha = run(Some(&bare), &["rev-parse", "origin/orphan-feature"]).unwrap();
        run(
            Some(&bare),
            &["update-ref", "refs/heads/orphan-feature", &sha],
        )
        .unwrap();

        let result = branch_safety(&bare, "orphan-feature", "origin/main");
        assert_eq!(
            result,
            BranchSafety::PushedToRemote,
            "orphan branch on remote should be PushedToRemote (not a hard Unmerged block)"
        );
    }

    #[test]
    fn test_branch_safety_orphan_local_only() {
        // An orphan branch that exists only locally (never pushed) must be Unmerged
        // since the code would be permanently lost on deletion.
        let (bare, source, _bt, _st) = setup_bare_repo();

        commit_on_orphan_branch(&source, "orphan-local", "orphan-local.txt");
        fetch(&bare, true).unwrap();

        let sha = run(Some(&bare), &["rev-parse", "origin/orphan-local"]).unwrap();
        run(
            Some(&bare),
            &["update-ref", "refs/heads/orphan-local", &sha],
        )
        .unwrap();

        // Delete the remote tracking ref — makes it local-only
        run(
            Some(&bare),
            &["update-ref", "-d", "refs/remotes/origin/orphan-local"],
        )
        .unwrap();

        let result = branch_safety(&bare, "orphan-local", "origin/main");
        assert_eq!(
            result,
            BranchSafety::Unmerged,
            "local-only orphan branch must be Unmerged (would be lost on deletion)"
        );
    }

    #[test]
    fn test_try_merge_base_nonexistent_ref_is_err_not_none() {
        // git merge-base with a nonexistent ref exits 128 (fatal), not 1.
        // try_merge_base must propagate this as Err so branch_safety fails
        // closed (Unmerged) rather than silently treating it as Ok(None) and
        // falling through to PushedToRemote.
        let (bare, _source, _bt, _st) = setup_bare_repo();
        let result = try_merge_base(&bare, "definitely-does-not-exist-xyz", "origin/main");
        assert!(
            result.is_err(),
            "nonexistent ref must be Err, not Ok(None): {:?}",
            result
        );
    }

    /// Regression for the unborn-branch bug (#92).
    ///
    /// Older git does not create refs/remotes/origin/HEAD when fetching into a
    /// bare mirror — absent on 2.43, present on 2.55. Simulated here by deleting
    /// it, so the test reproduces the old behaviour on any git version.
    ///
    /// When this returned Err the caller fell back to creating an orphan branch,
    /// leaving the workspace repo with no commits and every file staged as added.
    #[test]
    fn default_branch_from_mirror_falls_back_to_mirror_head() {
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream");
        std::fs::create_dir_all(&upstream).unwrap();
        // Deliberately not "main": the bug only bites on a non-main default.
        for args in [
            vec!["init", "--initial-branch=master"],
            vec!["config", "user.email", "t@t.local"],
            vec!["config", "user.name", "T"],
            vec!["config", "commit.gpgsign", "false"],
            vec!["commit", "--allow-empty", "-m", "initial"],
        ] {
            run(Some(&upstream), &args).unwrap();
        }

        let mirror = tmp.path().join("mirror.git");
        clone_bare(upstream.to_str().unwrap(), &mirror).unwrap();
        configure_fetch_refspec(&mirror).unwrap();
        let _ = fetch(&mirror, false);

        // Reproduce the older-git state.
        let _ = run(
            Some(&mirror),
            &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
        );
        assert!(
            !ref_exists(&mirror, "refs/remotes/origin/HEAD"),
            "precondition: the ref older git omits must be absent"
        );

        assert_eq!(
            default_branch_from_mirror(&mirror).unwrap(),
            Some("master".to_string()),
            "must fall back to the mirror's own HEAD instead of failing"
        );
    }

    #[test]
    fn default_branch_from_empty_mirror_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let mirror = tmp.path().join("mirror.git");
        run(None, &["init", "--bare", mirror.to_str().unwrap()]).unwrap();

        assert_eq!(default_branch_from_mirror(&mirror).unwrap(), None);
    }

    #[test]
    fn default_branch_from_nonempty_mirror_with_missing_head_is_error() {
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream");
        std::fs::create_dir_all(&upstream).unwrap();
        for args in [
            vec!["init", "--initial-branch=main"],
            vec!["config", "user.email", "t@t.local"],
            vec!["config", "user.name", "T"],
            vec!["config", "commit.gpgsign", "false"],
            vec!["commit", "--allow-empty", "-m", "initial"],
        ] {
            run(Some(&upstream), &args).unwrap();
        }

        let mirror = tmp.path().join("mirror.git");
        clone_bare(upstream.to_str().unwrap(), &mirror).unwrap();
        run(
            Some(&mirror),
            &["symbolic-ref", "HEAD", "refs/heads/missing"],
        )
        .unwrap();

        let err = default_branch_from_mirror(&mirror).unwrap_err();
        assert!(
            err.to_string().contains("mirror is not empty"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn default_branch_from_mirror_requires_exact_head_ref() {
        let tmp = tempfile::tempdir().unwrap();
        let mirror = tmp.path().join("mirror.git");
        run(None, &["init", "--bare", mirror.to_str().unwrap()]).unwrap();
        let tree = run(Some(&mirror), &["mktree"]).unwrap();
        let commit = run_with_env(
            Some(&mirror),
            &["commit-tree", &tree, "-m", "initial"],
            &[
                ("GIT_AUTHOR_NAME", "T"),
                ("GIT_AUTHOR_EMAIL", "t@t.local"),
                ("GIT_COMMITTER_NAME", "T"),
                ("GIT_COMMITTER_EMAIL", "t@t.local"),
            ],
        )
        .unwrap();
        run(
            Some(&mirror),
            &["update-ref", "refs/heads/main/topic", &commit],
        )
        .unwrap();
        run(Some(&mirror), &["symbolic-ref", "HEAD", "refs/heads/main"]).unwrap();

        let err = default_branch_from_mirror(&mirror).unwrap_err();
        assert!(
            err.to_string().contains("mirror is not empty"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn exact_ref_exists_distinguishes_present_and_missing_refs() {
        let tmp = tempfile::tempdir().unwrap();
        let mirror = tmp.path().join("mirror.git");
        run(None, &["init", "--bare", mirror.to_str().unwrap()]).unwrap();
        let tree = run(Some(&mirror), &["mktree"]).unwrap();
        let commit = run_with_env(
            Some(&mirror),
            &["commit-tree", &tree, "-m", "initial"],
            &[
                ("GIT_AUTHOR_NAME", "T"),
                ("GIT_AUTHOR_EMAIL", "t@t.local"),
                ("GIT_COMMITTER_NAME", "T"),
                ("GIT_COMMITTER_EMAIL", "t@t.local"),
            ],
        )
        .unwrap();
        run(Some(&mirror), &["update-ref", "refs/heads/main", &commit]).unwrap();

        assert!(exact_ref_exists(&mirror, "refs/heads/main").unwrap());
        assert!(!exact_ref_exists(&mirror, "refs/heads/missing").unwrap());
    }

    #[test]
    fn show_ref_exit_codes_distinguish_refs_from_git_failures() {
        assert_eq!(classify_show_ref_exit(Some(0)), Some(true));
        assert_eq!(classify_show_ref_exit(Some(1)), Some(false));
        assert_eq!(classify_show_ref_exit(Some(2)), None);
        assert_eq!(classify_show_ref_exit(None), None);
    }

    // --- strip_ref_branch unit tests ---

    #[test]
    fn strip_ref_branch_simple_branch() {
        assert_eq!(
            strip_ref_branch("refs/remotes/origin/main", "origin").unwrap(),
            "main"
        );
    }

    #[test]
    fn strip_ref_branch_slash_branch() {
        // Branch names with slashes must not be truncated at the first slash.
        assert_eq!(
            strip_ref_branch("refs/remotes/origin/release/2.x", "origin").unwrap(),
            "release/2.x"
        );
    }

    #[test]
    fn strip_ref_branch_heads_fallback() {
        // Bare mirror clones write refs/heads/<branch> rather than refs/remotes/origin/<branch>.
        assert_eq!(
            strip_ref_branch("refs/heads/main", "origin").unwrap(),
            "main"
        );
        assert_eq!(
            strip_ref_branch("refs/heads/release/2.x", "origin").unwrap(),
            "release/2.x"
        );
    }

    #[test]
    fn strip_ref_branch_wrong_remote_prefix_is_err() {
        // A refs/remotes/upstream/… ref must not match when remote="origin".
        let result = strip_ref_branch("refs/remotes/upstream/main", "origin");
        assert!(
            result.is_err(),
            "wrong remote prefix should be Err: {:?}",
            result
        );
    }

    #[test]
    fn strip_ref_branch_unrecognized_prefix_is_err() {
        let result = strip_ref_branch("refs/tags/v1.0", "origin");
        assert!(
            result.is_err(),
            "unrecognized prefix should be Err: {:?}",
            result
        );
    }

    #[test]
    fn strip_ref_branch_empty_ref_is_err() {
        let result = strip_ref_branch("", "origin");
        assert!(result.is_err(), "empty ref should be Err: {:?}", result);
    }

    #[test]
    fn strip_ref_branch_empty_remote_is_err() {
        let result = strip_ref_branch("refs/remotes/origin/main", "");
        assert!(result.is_err(), "empty remote should be Err: {:?}", result);
    }

    /// Resolve a file conflict by writing resolved content and staging it.
    fn resolve_conflict(clone: &Path, file: &str, content: &str) {
        std::fs::write(clone.join(file), content).unwrap();
        let out = StdCommand::new("git")
            .args(["add", file])
            .current_dir(clone)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git add {}: {}",
            file,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn test_rebase_continue() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // Set up a conflict: local commit and upstream commit on the same file
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        // Attempt rebase — expect failure, leaving .git/rebase-merge in place
        let result = rebase_onto(&clone, "origin/main");
        assert!(result.is_err(), "rebase_onto should fail with conflict");
        assert!(
            clone.join(".git/rebase-merge").exists(),
            ".git/rebase-merge must exist before rebase_continue"
        );

        // Resolve the conflict out-of-band: write a merged resolution and stage it.
        // Must differ from both sides so the rebased commit is non-empty (git drops
        // empty commits by default, which would give commit_count = 0).
        resolve_conflict(&clone, "conflict.txt", "resolved merged content");

        // Resume the rebase
        let result = rebase_continue(&clone).expect("rebase_continue should succeed");
        assert_eq!(
            result,
            SyncAction::Resumed { commits: 1 },
            "should have resumed with 1 rebased commit"
        );

        // Rebase state must be cleaned up
        assert!(
            !clone.join(".git/rebase-merge").exists(),
            ".git/rebase-merge should be gone after successful rebase_continue"
        );
        assert!(
            in_progress_op(&clone).is_none(),
            "in_progress_op should return None after rebase_continue"
        );
    }

    #[test]
    fn test_rebase_continue_apply_backend() {
        let (clone, source, _ct, _st) = setup_clone_repo();
        run(Some(&clone), &["config", "rebase.backend", "apply"]).unwrap();

        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");
        assert!(rebase_onto(&clone, "origin/main").is_err());
        assert!(clone.join(".git/rebase-apply").exists());

        resolve_conflict(&clone, "conflict.txt", "resolved merged content");
        assert_eq!(
            rebase_continue(&clone).expect("apply-backend rebase should resume"),
            SyncAction::Resumed { commits: 1 }
        );
        assert!(in_progress_op(&clone).is_none());
    }

    #[test]
    fn test_in_progress_op_follows_git_dir_indirection() {
        let (clone, _source, _ct, _st) = setup_clone_repo();
        let worktree_parent = tempfile::tempdir().unwrap();
        let worktree = worktree_parent.path().join("linked");
        let out = StdCommand::new("git")
            .args([
                "worktree",
                "add",
                worktree.to_str().unwrap(),
                "-b",
                "linked",
            ])
            .current_dir(&clone)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(worktree.join(".git").is_file());

        let merge_head = run(Some(&worktree), &["rev-parse", "--git-path", "MERGE_HEAD"])
            .map(PathBuf::from)
            .unwrap();
        std::fs::write(
            merge_head,
            run(Some(&worktree), &["rev-parse", "HEAD"]).unwrap(),
        )
        .unwrap();

        assert_eq!(in_progress_op(&worktree), Some(InProgressOp::Merge));
    }

    #[test]
    fn test_in_progress_branch_reads_rebase_source_branch() {
        let (clone, source, _ct, _st) = setup_clone_repo();
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");
        assert!(rebase_onto(&clone, "origin/main").is_err());

        assert_eq!(
            in_progress_branch(&clone, &InProgressOp::Rebase).unwrap(),
            "feature"
        );
    }

    #[test]
    fn test_in_progress_branch_reads_merge_source_branch() {
        let (clone, source, _ct, _st) = setup_clone_repo();
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");
        assert!(merge_from(&clone, "origin/main").is_err());

        assert_eq!(
            in_progress_branch(&clone, &InProgressOp::Merge).unwrap(),
            "feature"
        );
    }

    #[test]
    fn test_merge_continue() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // Set up a conflict: local commit and upstream commit on the same file
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        // Attempt merge — expect failure, leaving .git/MERGE_HEAD in place
        let result = merge_from(&clone, "origin/main");
        assert!(result.is_err(), "merge_from should fail with conflict");
        assert!(
            clone.join(".git/MERGE_HEAD").exists(),
            ".git/MERGE_HEAD must exist before merge_continue"
        );

        // Resolve the conflict out-of-band: write resolved content and stage it
        resolve_conflict(&clone, "conflict.txt", "resolved content");

        // Resume the merge
        let result = merge_continue(&clone).expect("merge_continue should succeed");
        assert_eq!(
            result,
            SyncAction::Resumed { commits: 1 },
            "should have resumed with 1 merge commit"
        );

        // Merge state must be cleaned up
        assert!(
            !clone.join(".git/MERGE_HEAD").exists(),
            ".git/MERGE_HEAD should be gone after successful merge_continue"
        );
        assert!(
            in_progress_op(&clone).is_none(),
            "in_progress_op should return None after merge_continue"
        );
    }

    /// Verify that calling `rebase_continue` while conflicts are still present
    /// (file not staged after resolution) returns `Err` AND leaves the repo
    /// in its mid-rebase state. This exercises the Paused re-probe path used
    /// by the live sync path when a rebase remains unresolved.
    #[test]
    fn test_rebase_continue_still_paused_when_conflicts_unresolved() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // Create a conflict: origin and local modify the same file.
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        // Start the rebase — it must fail and leave .git/rebase-merge.
        let result = rebase_onto(&clone, "origin/main");
        assert!(result.is_err(), "rebase_onto should fail with conflict");
        assert_eq!(
            in_progress_op(&clone),
            Some(InProgressOp::Rebase),
            "repo must be mid-rebase before calling rebase_continue"
        );

        // Attempt to continue WITHOUT resolving — no `git add`, conflicts still present.
        let continue_result = rebase_continue(&clone);
        assert!(
            continue_result.is_err(),
            "rebase_continue with unresolved conflicts must return Err"
        );

        // The repo must still be mid-rebase (state preserved, not auto-aborted).
        assert_eq!(
            in_progress_op(&clone),
            Some(InProgressOp::Rebase),
            "in_progress_op must still return Some(Rebase) after a failed rebase_continue"
        );
        assert!(
            clone.join(".git/rebase-merge").exists(),
            ".git/rebase-merge must persist after a failed rebase_continue"
        );
    }

    /// Verify that calling `merge_continue` while conflicts are still present
    /// returns `Err` AND leaves the repo in its mid-merge state. This exercises
    /// the Paused re-probe path used by live sync for an unresolved merge.
    #[test]
    fn test_merge_continue_still_paused_when_conflicts_unresolved() {
        let (clone, source, _ct, _st) = setup_clone_repo();

        // Create a conflict: origin and local modify the same file.
        local_commit(&clone, "conflict.txt", "local version");
        advance_origin(&source, &clone, "main", "conflict.txt", "upstream version");

        // Start the merge — it must fail and leave .git/MERGE_HEAD.
        let result = merge_from(&clone, "origin/main");
        assert!(result.is_err(), "merge_from should fail with conflict");
        assert_eq!(
            in_progress_op(&clone),
            Some(InProgressOp::Merge),
            "repo must be mid-merge before calling merge_continue"
        );

        // Attempt to continue WITHOUT resolving — no `git add`, conflicts still present.
        let continue_result = merge_continue(&clone);
        assert!(
            continue_result.is_err(),
            "merge_continue with unresolved conflicts must return Err"
        );

        // The repo must still be mid-merge (state preserved, not auto-aborted).
        assert_eq!(
            in_progress_op(&clone),
            Some(InProgressOp::Merge),
            "in_progress_op must still return Some(Merge) after a failed merge_continue"
        );
        assert!(
            clone.join(".git/MERGE_HEAD").exists(),
            ".git/MERGE_HEAD must persist after a failed merge_continue"
        );
    }
}
