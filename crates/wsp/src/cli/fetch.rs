use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Result, bail};
use clap::{ArgMatches, Command};

use crate::context::InvocationContext;
use crate::transport;
use wsp_core::config::{self, Paths};
use wsp_core::gc;
use wsp_core::git;
use wsp_core::giturl;
use wsp_core::mirror;
use wsp_core::output::{FetchOutput, FetchRepoResult, Output};
use wsp_core::progress;
use wsp_core::workspace;

/// Publish the batch before concurrent Git children can own the terminal.
fn announce_fetch(names: impl Iterator<Item = String>, total: usize) {
    if total > 1 {
        let names = names.take(8).collect::<Vec<_>>().join(", ");
        let remaining = total.saturating_sub(8);
        if remaining == 0 {
            progress::terminal_context(format!("Fetching {total} repositories: {names}"));
        } else {
            progress::terminal_context(format!(
                "Fetching {total} repositories: {names}, +{remaining} more"
            ));
        }
    }
}

/// Fetch each mirror from upstream in parallel, reporting each result as it
/// arrives.
///
/// `wsp new` and `wsp add` both build their clones from local bare mirrors, so
/// without this they reproduce whatever the mirror last saw. That affects more
/// than file contents: `wsp add` decides whether to track the workspace branch
/// by looking for `refs/remotes/origin/<branch>` in the mirror, so a stale
/// mirror makes a recently pushed branch look nonexistent and starts a fresh
/// one from origin/default instead.
///
/// Failures are reported but not fatal — a mirror that cannot be reached still
/// has its previous contents, which is better than refusing to create the
/// workspace.
pub(crate) fn prefetch_mirrors(mirrors: &[(String, PathBuf)]) {
    if mirrors.is_empty() {
        return;
    }
    fetch_mirrors_observed(mirrors, true, |id, result| match result {
        Ok(()) => progress::eprintln!("  ok    {}", giturl::display_identity(id)),
        Err(e) => progress::eprintln!("  FAIL  {} ({})", giturl::display_identity(id), e),
    });
}

/// Fetch mirrors in parallel through the invocation observer. Results retain
/// the input order so callers can format their own
/// repository labels and failures.
pub(crate) fn fetch_mirrors_with_progress(
    mirrors: &[(String, PathBuf)],
    prune: bool,
) -> Vec<(String, Result<()>)> {
    fetch_mirrors_observed(mirrors, prune, |_, _| {})
}

fn fetch_mirrors_observed(
    mirrors: &[(String, PathBuf)],
    prune: bool,
    on_result: impl Fn(&str, &Result<()>) + Sync,
) -> Vec<(String, Result<()>)> {
    if mirrors.is_empty() {
        return Vec::new();
    }
    let total = mirrors.len();
    announce_fetch(
        mirrors.iter().map(|(id, _)| giturl::display_identity(id)),
        total,
    );
    let results = Mutex::new(Vec::with_capacity(total));
    let display = progress::Progress::start(format!(
        "{}: {}",
        mirror_progress(0, total),
        giturl::display_identity(&mirrors[0].0)
    ));
    let reporter = display.reporter();
    reporter.measured_with_fraction(
        format!(
            "{}: {}",
            mirror_progress(0, total),
            giturl::display_identity(&mirrors[0].0)
        ),
        giturl::display_identity(&mirrors[0].0),
        "Fetching mirrors".into(),
        format!("0/{total}"),
        Some(progress::Fraction {
            completed: 0,
            total: total as u64,
        }),
    );

    std::thread::scope(|s| {
        let handles: Vec<_> = mirrors
            .iter()
            .enumerate()
            .map(|(index, (id, mirror_dir))| {
                let results = &results;
                let reporter = reporter.clone();
                let on_result = &on_result;
                s.spawn(move || {
                    let _git_policy = wsp_core::git_policy::repository(id);
                    let _operation = progress::Progress::start(format!(
                        "Fetching {}",
                        giturl::display_identity(id)
                    ));
                    let result = git::fetch(mirror_dir, prune);
                    on_result(id, &result);
                    let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
                    results.push((index, id, result));
                    let active = mirrors
                        .iter()
                        .enumerate()
                        .find(|(index, _)| !results.iter().any(|(done, _, _)| done == index))
                        .map(|(_, (id, _))| giturl::display_identity(id));
                    reporter.measured_with_fraction(
                        match active {
                            Some(ref id) => {
                                format!("{}: {id}", mirror_progress(results.len(), total))
                            }
                            None => mirror_progress(results.len(), total),
                        },
                        active.unwrap_or_else(|| "mirrors".into()),
                        "Fetching mirrors".into(),
                        format!("{}/{total}", results.len()),
                        Some(progress::Fraction {
                            completed: results.len() as u64,
                            total: total as u64,
                        }),
                    );
                })
            })
            .collect();

        for (index, handle) in handles.into_iter().enumerate() {
            if let Err(panic) = handle.join() {
                let message = panic
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".to_string());
                results.lock().unwrap_or_else(|e| e.into_inner()).push((
                    index,
                    &mirrors[index].0,
                    Err(anyhow::anyhow!("thread panicked: {message}")),
                ));
            }
        }
    });

    display.finish();
    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    results.sort_by_key(|(index, _, _)| *index);
    results
        .into_iter()
        .map(|(_, id, result)| (id.clone(), result))
        .collect()
}

fn mirror_progress(completed: usize, total: usize) -> String {
    let digits = total.to_string().len();
    format!("{completed:>digits$}/{total} mirrors")
}

pub fn cmd() -> Command {
    Command::new("fetch")
        .about("Fetch updates for workspace repos")
        .long_about(
            "Fetch updates for workspace repos.\n\n\
             Fetches from upstream into the bare mirror, then propagates to each clone via \
             local path-based fetch. This two-layer fetch means upstream is only contacted \
             once per repo, regardless of how many workspaces share it.",
        )
        .arg(
            clap::Arg::new("all")
                .long("all")
                .action(clap::ArgAction::SetTrue)
                .help("Fetch all registered repos (not just current workspace)"),
        )
        .arg(
            clap::Arg::new("prune")
                .long("prune")
                .action(clap::ArgAction::SetTrue)
                .help("Prune deleted remote branches"),
        )
}

pub fn run(matches: &ArgMatches, paths: &Paths) -> Result<Output> {
    let operation = progress::Progress::start("Preparing mirror refresh");
    let all = matches.get_flag("all");
    let prune = matches.get_flag("prune");

    // Detect current workspace (if not --all)
    let current_ws: Option<(std::path::PathBuf, workspace::Metadata)> = if !all {
        let cwd = crate::shellcd::invocation_dir()?;
        match workspace::detect(&cwd) {
            Ok(ws_dir) => {
                gc::check_workspace(&ws_dir, /* read_only */ false)?;
                let meta = workspace::load_metadata(&ws_dir)?;
                Some((ws_dir, meta))
            }
            Err(_) => None,
        }
    } else {
        None
    };

    // Loaded once: --all reads the repo list from it, and ref propagation uses
    // it to tell an unregistered repo from a registered one whose mirror is
    // gone. A workspace-scoped fetch still works without a readable config —
    // only the precision of that warning suffers.
    let cfg = match config::Config::load_from(&paths.config_path) {
        Ok(cfg) => cfg,
        Err(e) if all => bail!("loading config: {}", e),
        Err(_) => config::Config::default(),
    };

    let identities: Vec<String> = if all {
        cfg.repos.keys().cloned().collect()
    } else {
        match &current_ws {
            Some((_, meta)) => meta.repos.keys().cloned().collect(),
            None => bail!("not in a workspace, use --all to fetch all registered repos"),
        }
    };

    if identities.is_empty() {
        return Ok(Output::Fetch(FetchOutput {
            workspace: current_ws
                .as_ref()
                .map(|(_, m)| m.name.clone())
                .unwrap_or_default(),
            context: None,
            repos: vec![],
        }));
    }

    // Phase 1: Fetch mirrors (network, parallel)
    let repos: Vec<(String, std::path::PathBuf)> = identities
        .into_iter()
        .filter_map(|id| match giturl::Parsed::from_identity(&id) {
            Ok(parsed) => Some((id, mirror::dir(&paths.mirrors_dir, &parsed))),
            Err(e) => {
                progress::eprintln!("  {}: error parsing identity: {}", id, e);
                None
            }
        })
        .collect();

    let ids: Vec<String> = repos.iter().map(|(id, _)| id.clone()).collect();
    let shortnames = giturl::shortnames(&ids);

    operation.update(format!("Fetching {} registered repositories", repos.len()));
    let results = fetch_mirrors_observed(&repos, prune, |id, result| {
        let name = shortnames.get(id).map(|s| s.as_str()).unwrap_or(id);
        match result {
            Ok(()) => progress::eprintln!("  ok    {}", name),
            Err(e) => progress::eprintln!("  FAIL  {} ({})", name, e),
        }
    });

    // Phase 2: Propagate mirror refs to workspace clones
    operation.update("Propagating fetched refs to workspaces".into());
    let propagation = progress::Progress::start("Propagating fetched refs to workspaces");
    if all {
        // Propagate to all workspaces
        if let Ok(ws_names) = workspace::list_all(&paths.workspaces_dir) {
            for (index, ws_name) in ws_names.iter().enumerate() {
                propagation.update(format!(
                    "Propagating fetched refs to {ws_name} ({}/{})",
                    index + 1,
                    ws_names.len()
                ));
                let ws_dir = workspace::dir(&paths.workspaces_dir, ws_name);
                if let Ok(meta) = workspace::load_metadata(&ws_dir) {
                    workspace::propagate_mirror_to_clones(
                        &paths.mirrors_dir,
                        &ws_dir,
                        &meta,
                        &cfg,
                        prune,
                    );
                }
            }
        }
    } else if let Some((ws_dir, meta)) = &current_ws {
        propagation.update(format!("Propagating fetched refs to {}", meta.name));
        workspace::propagate_mirror_to_clones(&paths.mirrors_dir, ws_dir, meta, &cfg, prune);
    }

    propagation.finish();
    let output = FetchOutput {
        workspace: current_ws
            .as_ref()
            .map(|(_, m)| m.name.clone())
            .unwrap_or_default(),
        context: None,
        repos: results
            .into_iter()
            .map(|(id, result)| {
                let name = shortnames.get(&id).cloned().unwrap_or_else(|| id.clone());
                FetchRepoResult {
                    identity: id,
                    shortname: name,
                    ok: result.is_ok(),
                    transport: "mirror".into(),
                    fallback_reason: None,
                    error: result.err().map(|e| e.to_string()),
                }
            })
            .collect(),
    };

    Ok(Output::Fetch(output))
}

/// Fetch a mounted workspace without requiring a registry or mirror store.
///
/// This path is selected for a mounted workspace on both the host and in an
/// isolated sandbox. Each member still selects its eligible mirror or direct
/// origin independently, so a repository added while isolated remains usable
/// when host access returns.
pub fn run_context(matches: &ArgMatches, context: &InvocationContext) -> Result<Output> {
    if matches.get_flag("all") {
        return run(matches, context.require_host_paths()?);
    }

    let operation = progress::Progress::start("Preparing workspace refresh");
    let ws_dir = context.workspace_dir(None)?;
    let meta =
        workspace::load_metadata(&ws_dir).map_err(|e| anyhow::anyhow!("reading workspace: {e}"))?;
    operation.update(format!("Fetching workspace {}", meta.name));
    gc::check_workspace(&ws_dir, /* read_only */ false)?;
    let prune = matches.get_flag("prune");
    let mut repos = Vec::new();
    let mut refreshes = Vec::new();
    for identity in meta.repos.keys() {
        let dir_name = match meta.dir_name(identity) {
            Ok(dir_name) => dir_name,
            Err(error) => {
                repos.push(FetchRepoResult {
                    identity: identity.clone(),
                    shortname: identity.rsplit('/').next().unwrap_or(identity).to_string(),
                    ok: false,
                    transport: "none".into(),
                    fallback_reason: None,
                    error: Some(error.to_string()),
                });
                continue;
            }
        };
        refreshes.push((identity.clone(), dir_name.clone(), ws_dir.join(&dir_name)));
    }
    for (identity, shortname, result) in
        refresh_workspace_repos(context, &ws_dir, &refreshes, prune)
    {
        let (ok, transport, fallback_reason, error) = match result {
            Ok(refresh) => (
                true,
                transport_name(refresh.transport).into(),
                refresh.fallback_reason.map(str::to_string),
                None,
            ),
            Err(error) => (false, "none".into(), None, Some(error.to_string())),
        };
        repos.push(FetchRepoResult {
            identity,
            shortname,
            ok,
            transport,
            fallback_reason,
            error,
        });
    }

    Ok(Output::Fetch(FetchOutput {
        workspace: meta.name,
        context: Some(context.output_context(&ws_dir)),
        repos,
    }))
}

/// Refresh workspace members concurrently and keep progress on stderr so JSON
/// output remains a single structured document on stdout. Results retain the
/// metadata order even though completion messages deliberately arrive as each
/// transport operation finishes.
pub(crate) fn refresh_workspace_repos(
    context: &InvocationContext,
    workspace_root: &std::path::Path,
    repos: &[(String, String, PathBuf)],
    prune: bool,
) -> Vec<(String, String, Result<transport::RefreshResult>)> {
    if repos.is_empty() {
        return Vec::new();
    }
    announce_fetch(repos.iter().map(|(_, name, _)| name.clone()), repos.len());
    let display =
        progress::Progress::start(format!("Fetching repos 0/{}: {}", repos.len(), repos[0].1));
    let reporter = display.reporter();
    reporter.measured_with_fraction(
        format!("Fetching repos 0/{}: {}", repos.len(), repos[0].1),
        repos[0].1.clone(),
        "Fetching repos".into(),
        format!("0/{}", repos.len()),
        Some(progress::Fraction {
            completed: 0,
            total: repos.len() as u64,
        }),
    );

    let progress = Mutex::new(());
    let results = Mutex::new(Vec::with_capacity(repos.len()));
    std::thread::scope(|scope| {
        let handles: Vec<_> = repos
            .iter()
            .enumerate()
            .map(|(index, (identity, shortname, clone_dir))| {
                let progress = &progress;
                let results = &results;
                let reporter = reporter.clone();
                scope.spawn(move || {
                    let result = transport::refresh_clone(
                        context.paths.as_ref(),
                        context.allows_mirror_write(),
                        workspace_root,
                        clone_dir,
                        identity,
                        prune,
                        context.direct_transport_reason(),
                    );
                    let _lock = progress.lock().unwrap_or_else(|e| e.into_inner());
                    match &result {
                        Ok(_) => progress::eprintln!("  ok    {shortname}"),
                        Err(error) => progress::eprintln!("  FAIL  {shortname} ({error})"),
                    }
                    let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
                    results.push((index, identity.clone(), shortname.clone(), result));
                    let active = repos
                        .iter()
                        .enumerate()
                        .find(|(index, _)| !results.iter().any(|(done, _, _, _)| done == index))
                        .map(|(_, (_, name, _))| name.as_str());
                    reporter.measured_with_fraction(
                        match active {
                            Some(name) => {
                                format!("Fetching repos {}/{}: {name}", results.len(), repos.len())
                            }
                            None => format!("Fetched repos {}/{}", results.len(), repos.len()),
                        },
                        active.unwrap_or("repositories").into(),
                        "Fetching repos".into(),
                        format!("{}/{}", results.len(), repos.len()),
                        Some(progress::Fraction {
                            completed: results.len() as u64,
                            total: repos.len() as u64,
                        }),
                    );
                })
            })
            .collect();
        for handle in handles {
            if handle.join().is_err() {
                // A worker only owns one result slot; record an explicit error
                // below if one ever panics rather than silently losing a repo.
            }
        }
    });
    display.finish();
    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    // A panic is not expected from transport code. Preserve the output shape
    // if it occurs by filling any missing metadata entry with a clear failure.
    for (index, (identity, shortname, _)) in repos.iter().enumerate() {
        if !results.iter().any(|(seen, _, _, _)| *seen == index) {
            results.push((
                index,
                identity.clone(),
                shortname.clone(),
                Err(anyhow::anyhow!("refresh worker panicked")),
            ));
        }
    }
    results.sort_by_key(|(index, _, _, _)| *index);
    results
        .into_iter()
        .map(|(_, identity, shortname, result)| (identity, shortname, result))
        .collect()
}

pub(crate) fn transport_name(transport: transport::RefreshTransport) -> &'static str {
    match transport {
        transport::RefreshTransport::Mirror => "mirror",
        transport::RefreshTransport::DirectOrigin => "direct",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    #[test]
    fn renders_aggregate_mirror_progress() {
        let cases = [(0, "0/3 mirrors"), (1, "1/3 mirrors"), (3, "3/3 mirrors")];

        for (completed, expected) in cases {
            assert_eq!(mirror_progress(completed, 3), expected);
        }
    }

    fn git_in(dir: &std::path::Path, args: &[&str]) {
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

    /// An upstream repo with one commit on `main`, plus a bare mirror of it
    /// built the same way `wsp` builds mirrors (`clone_bare` +
    /// `configure_fetch_refspec`), so the refspec behaviour matches production.
    fn upstream_and_mirror() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream");
        std::fs::create_dir_all(&upstream).unwrap();
        git_in(&upstream, &["init", "--initial-branch=main"]);
        git_in(&upstream, &["config", "user.email", "test@test.local"]);
        git_in(&upstream, &["config", "user.name", "Test"]);
        git_in(&upstream, &["config", "commit.gpgsign", "false"]);
        git_in(&upstream, &["commit", "--allow-empty", "-m", "initial"]);

        let mirror = tmp.path().join("mirror.git");
        git::clone_bare(upstream.to_str().unwrap(), &mirror).unwrap();
        git::configure_fetch_refspec(&mirror).unwrap();

        (tmp, upstream, mirror)
    }

    /// The bug this guards: `wsp add` decides whether to track the workspace
    /// branch by looking for `refs/remotes/origin/<branch>` in the mirror. On a
    /// mirror that was never refreshed, a branch pushed since then is invisible,
    /// so a tracking branch silently becomes a fresh one off origin/default.
    #[test]
    fn prefetch_picks_up_a_branch_pushed_after_the_mirror_was_made() {
        let (_tmp, upstream, mirror) = upstream_and_mirror();
        let remote_ref = "refs/remotes/origin/feature/x";

        git_in(&upstream, &["checkout", "-q", "-b", "feature/x"]);
        git_in(&upstream, &["commit", "--allow-empty", "-m", "later work"]);

        assert!(
            !git::ref_exists(&mirror, remote_ref),
            "precondition: a stale mirror must not know the new branch"
        );

        prefetch_mirrors(&[("acme/repo".to_string(), mirror.clone())]);

        assert!(
            git::ref_exists(&mirror, remote_ref),
            "after prefetch the mirror must see the branch that `wsp add` consults"
        );
    }

    /// Also picks up new commits on an existing branch — the plainer symptom of
    /// a stale mirror, where the clone is simply behind.
    #[test]
    fn prefetch_picks_up_new_commits_on_an_existing_branch() {
        let (_tmp, upstream, mirror) = upstream_and_mirror();
        let before = git::run(Some(&mirror), &["rev-parse", "refs/heads/main"]).unwrap();

        git_in(&upstream, &["commit", "--allow-empty", "-m", "later work"]);
        prefetch_mirrors(&[("acme/repo".to_string(), mirror.clone())]);

        let after = git::run(Some(&mirror), &["rev-parse", "refs/heads/main"]).unwrap();
        assert_ne!(
            before, after,
            "mirror should have advanced to the new commit"
        );
    }

    #[test]
    fn prefetch_on_empty_input_does_nothing() {
        prefetch_mirrors(&[]);
    }

    /// Best-effort contract: an unreachable mirror is reported, not fatal, so a
    /// single bad repo cannot block creating the workspace.
    #[test]
    fn prefetch_does_not_panic_when_a_mirror_is_unusable() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("not-a-repo.git");
        prefetch_mirrors(&[("acme/broken".to_string(), missing)]);
    }
}
