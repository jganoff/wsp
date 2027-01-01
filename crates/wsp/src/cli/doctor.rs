use std::fs;

use anyhow::Result;
use clap::{ArgMatches, Command};

use wsp_core::agentmd;
use wsp_core::config::{self, Paths};
use wsp_core::filelock;
use wsp_core::gc;
use wsp_core::git::{self, Hardlinks};
use wsp_core::giturl;
use wsp_core::lang;
use wsp_core::mirror;
use wsp_core::output::{CheckStatus, DoctorCheck, DoctorOutput, DoctorSummary, Output};
use wsp_core::template;
use wsp_core::workspace;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

pub fn cmd() -> Command {
    Command::new("doctor")
        .add(crate::shellnav::ShellNav::none())
        .about("Check workspace and global state for problems")
        .long_about(
            "Check workspace and global state for problems.\n\n\
             Validates config, mirrors, and workspace clones for invariant violations. \
             Run inside a workspace to also check that workspace's repos. Use --fix to \
             auto-repair fixable issues. Add --check-access to test current remote access \
             without terminal prompts (up to 15 seconds per remote); ordinary checks stay local.",
        )
        .arg(crate::git_access::check_access_arg())
        .arg(
            clap::Arg::new("fix")
                .long("fix")
                .action(clap::ArgAction::SetTrue)
                .help("Auto-fix fixable problems"),
        )
}

pub fn run_context(
    matches: &ArgMatches,
    context: &crate::context::InvocationContext,
) -> Result<Output> {
    let _progress = wsp_core::progress::Progress::start("Checking workspace health");
    let fix = matches.get_flag("fix");
    let mut checks = Vec::new();
    let mut fixed = 0usize;
    let cfg = &context.config;

    // --- Global checks ---
    if let Some(paths) = context
        .paths
        .as_ref()
        .filter(|_| !context.is_workspace_local())
    {
        let _global = wsp_core::progress::Progress::start("Checking global state");

        // 1. Config parseable
        let cfg_result = config::Config::load_from(&paths.config_path);
        match &cfg_result {
            Ok(cfg) => {
                checks.push(DoctorCheck {
                    scope: "global".into(),
                    check: "config-parseable".into(),
                    status: CheckStatus::Ok,
                    message: format!("config is valid ({} registered repos)", cfg.repos.len()),
                    fixable: false,
                    details: None,
                });
                wsp_core::progress::eprintln!(
                    "  ✓ config is valid ({} registered repos)",
                    cfg.repos.len()
                );
            }
            Err(e) => {
                checks.push(DoctorCheck {
                    scope: "global".into(),
                    check: "config-parseable".into(),
                    status: CheckStatus::Error,
                    message: format!("config failed to load: {}", e),
                    fixable: false,
                    details: None,
                });
                wsp_core::progress::eprintln!("  ✗ config failed to load: {}", e);
            }
        };
        if let Ok(cfg) = cfg_result {
            // G2. Config version skew
            check_config_version(&cfg, &mut checks);

            // G3. Branch prefix configured
            check_branch_prefix(&cfg, &mut checks);

            // 2. Mirrors exist for registered repos
            let mut missing_mirrors = Vec::new();
            for (identity, entry) in &cfg.repos {
                if let Ok(parsed) = giturl::parse(&entry.url)
                    && !mirror::exists(&paths.mirrors_dir, &parsed)
                {
                    missing_mirrors.push((identity.clone(), entry.url.clone()));
                }
            }
            if missing_mirrors.is_empty() {
                let mirror_count = cfg.repos.len();
                checks.push(DoctorCheck {
                    scope: "global".into(),
                    check: "mirrors-exist".into(),
                    status: CheckStatus::Ok,
                    message: format!("{} mirrors present", mirror_count),
                    fixable: false,
                    details: None,
                });
                wsp_core::progress::eprintln!("  ✓ {} mirrors present", mirror_count);
            } else {
                for (identity, url) in &missing_mirrors {
                    let fixable = true;
                    if fix && let Ok(parsed) = giturl::parse(url) {
                        match mirror::clone(&paths.mirrors_dir, &parsed, url) {
                            Ok(()) => {
                                checks.push(DoctorCheck {
                                    scope: "global".into(),
                                    check: "mirrors-exist".into(),
                                    status: CheckStatus::Ok,
                                    message: format!("{}: re-cloned mirror", identity),
                                    fixable,
                                    details: None,
                                });
                                wsp_core::progress::eprintln!("  ✓ {}: re-cloned mirror", identity);
                                fixed += 1;
                                continue;
                            }
                            Err(e) => {
                                checks.push(DoctorCheck {
                                    scope: "global".into(),
                                    check: "mirrors-exist".into(),
                                    status: CheckStatus::Error,
                                    message: format!(
                                        "{}: mirror missing, fix failed: {}",
                                        identity, e
                                    ),
                                    fixable,
                                    details: None,
                                });
                                wsp_core::progress::eprintln!(
                                    "  ✗ {}: mirror missing, fix failed: {}",
                                    identity,
                                    e
                                );
                                continue;
                            }
                        }
                    }
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "mirrors-exist".into(),
                        status: CheckStatus::Warn,
                        message: format!("{}: mirror missing", identity),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!("  ⚠ {}: mirror missing", identity);
                }
            }

            // Local repositories still exist at the path they were registered by
            check_local_repo_paths(&cfg, &mut checks);

            // G1. Orphaned mirrors — mirrors dir entries with no config entry
            check_orphaned_mirrors(paths, &cfg, fix, &mut checks, &mut fixed);

            // G4. GC stale entries — entries past retention that should have been purged
            check_gc_stale_entries(paths, &cfg, fix, &mut checks, &mut fixed);

            // G5. GC orphaned entries — dirs in gc/ without valid metadata
            check_gc_orphaned_entries(paths, fix, &mut checks, &mut fixed);

            // G6. GC disk usage — informational
            check_gc_disk_usage(paths, &mut checks);

            // G3. Workspaces dir exists
            check_workspaces_dir_exists(paths, fix, &mut checks, &mut fixed);

            // G12. Clones can hardlink to mirrors
            check_workspaces_hardlinkable(paths, &mut checks);

            // G7. Template repos parseable
            check_template_repos_parseable(paths, &mut checks);

            // G8. Template repos registered (have mirrors)
            check_template_repos_registered(paths, &cfg, fix, &mut checks, &mut fixed);

            // G10. Global wspignore defaults
            check_wspignore_defaults(paths, fix, &mut checks, &mut fixed);

            // G11. Deprecated config keys — old-format keys that should be migrated
            check_deprecated_config_keys(paths, &cfg, fix, &mut checks, &mut fixed);
        }
    } else {
        let malformed = context.global_state == config::Availability::Malformed;
        wsp_core::progress::eprintln!("Host-only checks skipped; checking the mounted workspace.");
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "global-state-availability".into(),
            status: if malformed {
                CheckStatus::Error
            } else {
                CheckStatus::Ok
            },
            message: context.global_error.clone().unwrap_or_else(|| {
                "global checks unavailable; inspecting the mounted workspace only".into()
            }),
            fixable: false,
            details: Some(
                serde_json::json!({"availability": context.global_state, "checks_skipped": true}),
            ),
        });
    }

    // --- Workspace checks (if inside one) ---
    let cwd = crate::shellcd::invocation_dir()?;
    let mut inspected_workspace = None;
    if let Ok(ws_dir) = workspace::detect(&cwd) {
        inspected_workspace = Some(ws_dir.clone());
        let meta = workspace::load_metadata(&ws_dir)?;
        let ws_scope = format!("workspace/{}", meta.name);
        let _workspace =
            wsp_core::progress::Progress::start(format!("Checking workspace {}", meta.name));

        check_add_staging(&ws_dir, &ws_scope, &mut checks)?;

        // W1. Metadata version skew
        check_metadata_version(&meta, &ws_scope, &mut checks);

        if matches!(
            context.global_state,
            config::Availability::Available | config::Availability::ReadOnly
        ) && let Some(paths) = context.paths.as_ref()
        {
            // Earlier host repairs can register template repositories. Read the
            // registry again so one doctor --fix run captures those additions.
            match config::Config::load_from(&paths.config_path) {
                Ok(current) => check_registry_snapshot(
                    &ws_dir,
                    &meta,
                    &current,
                    &ws_scope,
                    fix,
                    &mut checks,
                    &mut fixed,
                ),
                Err(error) => checks.push(DoctorCheck {
                    scope: ws_scope.clone(),
                    check: "registry-snapshot".into(),
                    status: CheckStatus::Error,
                    message: format!("failed to read host registry for captured URLs: {error}"),
                    fixable: false,
                    details: None,
                }),
            }
        }

        // W4. Stale dirs map — orphaned entries in dirs collision map
        check_stale_dirs_map(&ws_dir, &meta, &ws_scope, fix, &mut checks, &mut fixed);

        // W12. Unregistered repos — workspace repos not in global registry
        if let Some(paths) = context.paths.as_ref() {
            check_unregistered_repos(
                &ws_dir,
                &meta,
                cfg,
                paths,
                &ws_scope,
                fix,
                &mut checks,
                &mut fixed,
            );
        }

        // W9. AGENTS.md / CLAUDE.md validity
        check_agents_md_valid(&ws_dir, &meta, &ws_scope, fix, &mut checks, &mut fixed);

        // W16. Bundled skill files are the stubs this binary installs
        check_skill_files(&ws_dir, &ws_scope, fix, &mut checks, &mut fixed);

        // W5. Missing dirs map — collision disambiguation needed but missing
        check_missing_dirs_map(&ws_dir, &meta, &ws_scope, fix, &mut checks, &mut fixed);

        // W11. go.work validity
        check_go_work_valid(&ws_dir, &meta, &ws_scope, fix, &mut checks, &mut fixed);

        // W14. Host Git overrides cannot be reconstructed from an isolated
        // workspace. Applying defaults there could overwrite the host's
        // intended clone settings, so repair drift only with a readable config.
        if matches!(
            context.global_state,
            config::Availability::Available | config::Availability::ReadOnly
        ) {
            let effective_cfg = meta.apply_workspace_config(cfg);
            let effective_gc = effective_cfg.effective_git_config();
            check_git_config_drift(
                &ws_dir,
                &meta,
                &effective_gc,
                &ws_scope,
                fix,
                &mut checks,
                &mut fixed,
            );
        }

        // Per-repo checks
        let repo_infos = meta.repo_infos(&ws_dir);
        for info in &repo_infos {
            let _repo = wsp_core::progress::Progress::start(format!(
                "Checking repository {}",
                info.identity
            ));
            let scope = format!("workspace/{}/{}", meta.name, info.dir_name);

            // Repo dir exists
            if info.error.is_some() || !info.clone_dir.exists() {
                checks.push(DoctorCheck {
                    scope: scope.clone(),
                    check: "repo-dir-exists".into(),
                    status: CheckStatus::Error,
                    message: format!("{}: directory missing", info.dir_name),
                    fixable: false,
                    details: None,
                });
                wsp_core::progress::eprintln!("  ✗ {}: directory missing", info.dir_name);
                continue;
            }

            if !check_head_resolves(&info.clone_dir, &info.dir_name, &scope, &mut checks) {
                continue;
            }

            // Origin remote exists
            if !git::has_remote(&info.clone_dir, "origin") {
                checks.push(DoctorCheck {
                    scope: scope.clone(),
                    check: "origin-remote-exists".into(),
                    status: CheckStatus::Error,
                    message: format!("{}: no origin remote", info.dir_name),
                    fixable: false,
                    details: None,
                });
                wsp_core::progress::eprintln!("  ✗ {}: no origin remote", info.dir_name);
                continue;
            }

            // W2. Legacy wsp-mirror remote
            check_legacy_wsp_mirror(
                &info.clone_dir,
                &info.dir_name,
                &scope,
                fix,
                &mut checks,
                &mut fixed,
            );

            // W7. In-progress git operation
            check_in_progress_op(&info.clone_dir, &info.dir_name, &scope, &mut checks);

            let clone_url = git::remote_get_configured_url(&info.clone_dir, "origin")?
                .trim()
                .to_string();
            // Identity matches (origin URL resolves to same identity as .wsp.yaml)
            let unregistered = !cfg.repos.contains_key(&info.identity);
            // A successful repair re-keys the member, so the remaining checks
            // read its new identity from the metadata the repair wrote.
            let mut identity = info.identity.clone();
            let mut rebound_meta = None;
            if let Ok(parsed) = giturl::parse(&clone_url) {
                let clone_identity = parsed.identity();
                if clone_identity != info.identity {
                    let Some(rebound) = check_identity_match(
                        &ws_dir,
                        &meta,
                        &info.identity,
                        &clone_identity,
                        &info.dir_name,
                        unregistered,
                        &scope,
                        fix,
                        &mut checks,
                        &mut fixed,
                    ) else {
                        continue;
                    };
                    identity = rebound.1;
                    rebound_meta = Some(rebound.0);
                }
            } else {
                checks.push(DoctorCheck {
                    scope: scope.clone(),
                    check: "identity-match".into(),
                    status: if unregistered {
                        CheckStatus::Error
                    } else {
                        CheckStatus::Warn
                    },
                    message: format!("{}: origin URL cannot be resolved to a repository identity; inspect origin and .wsp.yaml", info.dir_name),
                    fixable: false,
                    details: Some(serde_json::json!({ "clone_url": clone_url })),
                });
                continue;
            }

            // Registry membership is optional. A host registry must not silently
            // replace the clone's chosen remote when a workspace returns from isolation.
            if let Some(registered_url) = cfg.upstream_url(&identity)
                && !urls_equivalent(&clone_url, registered_url)
            {
                checks.push(DoctorCheck {
                    scope: scope.clone(),
                    check: "origin-url-match".into(),
                    status: CheckStatus::Warn,
                    message: format!("{}: origin differs from registry; inspect both URLs and explicitly update the intended one", info.dir_name),
                    fixable: false,
                    details: Some(serde_json::json!({
                        "clone_url": clone_url,
                        "registered_url": registered_url,
                    })),
                });
            }

            // W13. Mirror refspec
            check_mirror_refspec(
                &info.clone_dir,
                &info.dir_name,
                &scope,
                fix,
                &mut checks,
                &mut fixed,
            );

            // W15. Unapproved setup commands (resolved from all layers)
            if let Some(paths) = context
                .paths
                .as_ref()
                .filter(|_| !context.is_workspace_local())
            {
                check_unapproved_setup_commands(
                    &info.clone_dir,
                    &identity,
                    &info.dir_name,
                    &scope,
                    paths,
                    cfg,
                    rebound_meta.as_ref().unwrap_or(&meta),
                    fix,
                    &mut checks,
                    &mut fixed,
                );
            }

            // All checks passed for this repo
            checks.push(DoctorCheck {
                scope,
                check: "repo-ok".into(),
                status: CheckStatus::Ok,
                message: format!("{}: ok", info.dir_name),
                fixable: false,
                details: None,
            });
            wsp_core::progress::eprintln!("  ✓ {}: ok", info.dir_name);
        }
    }

    if matches.get_flag("check-access") {
        checks.extend(crate::git_access::checks(
            cfg,
            context
                .paths
                .as_ref()
                .filter(|_| !context.is_workspace_local()),
            inspected_workspace.as_deref(),
        )?);
    }

    // --- Summary ---
    let mut output = build_output(checks, fixed);
    output.context = context.is_workspace_local().then(|| {
        context.output_context(
            inspected_workspace
                .as_deref()
                .expect("workspace-local context has a detected workspace"),
        )
    });
    let summary = &output.summary;

    wsp_core::progress::eprintln!();
    if summary.warn == 0 && summary.error == 0 {
        if context.is_workspace_local() {
            wsp_core::progress::eprintln!(
                "Workspace checks passed; host-only checks were skipped."
            );
        } else {
            wsp_core::progress::eprintln!("All checks passed.");
        }
    } else {
        let mut parts = Vec::new();
        if summary.warn > 0 {
            parts.push(format!(
                "{} warning{}",
                summary.warn,
                if summary.warn == 1 { "" } else { "s" }
            ));
        }
        if summary.error > 0 {
            parts.push(format!(
                "{} error{}",
                summary.error,
                if summary.error == 1 { "" } else { "s" }
            ));
        }
        if fixed > 0 {
            parts.push(format!(
                "{} fix{} applied",
                fixed,
                if fixed == 1 { "" } else { "es" }
            ));
        }
        let msg = parts.join(", ");
        wsp_core::progress::eprintln!("{}.", msg);
        let any_fixable = output
            .checks
            .iter()
            .any(|c| c.status == CheckStatus::Warn && c.fixable);
        if any_fixable && !fix {
            wsp_core::progress::eprintln!("Run `wsp doctor --fix` to auto-fix.");
        }
    }

    Ok(Output::Doctor(output))
}

/// Staging contents may belong to a live peer or an interrupted add.
fn check_add_staging(
    ws_dir: &std::path::Path,
    scope: &str,
    checks: &mut Vec<DoctorCheck>,
) -> Result<()> {
    let _progress = wsp_core::progress::Progress::start("Checking add staging");
    for entry in fs::read_dir(ws_dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(".wsp-add-") {
            checks.push(DoctorCheck {
                scope: scope.into(),
                check: "repo-add-staging".into(),
                status: CheckStatus::Warn,
                message: format!("{} may contain an active or interrupted repo add; inspect it and confirm no add is running before removing it manually", entry.path().display()),
                fixable: false,
                details: Some(serde_json::json!({ "path": entry.path() })),
            });
        }
    }
    Ok(())
}

/// Check that HEAD names a commit before treating a non-empty repository as healthy.
/// A truly empty repository has no initial commit yet; an unborn branch in one
/// that already has history needs manual inspection before it is changed.
fn check_head_resolves(
    clone_dir: &std::path::Path,
    dir_name: &str,
    scope: &str,
    checks: &mut Vec<DoctorCheck>,
) -> bool {
    let _progress = wsp_core::progress::Progress::start("Checking repository HEAD");
    if git::branch_current(clone_dir).is_ok() {
        return true;
    }

    match git::has_any_commit(clone_dir) {
        Ok(false) => {
            checks.push(DoctorCheck {
                scope: scope.into(),
                check: "empty-repo".into(),
                status: CheckStatus::Ok,
                message: format!("{}: empty repository awaiting its first commit", dir_name),
                fixable: false,
                details: None,
            });
            wsp_core::progress::eprintln!(
                "  ✓ {}: empty repository awaiting its first commit",
                dir_name
            );
            return true;
        }
        Ok(true) => {}
        Err(e) => {
            checks.push(DoctorCheck {
                scope: scope.into(),
                check: "head-resolves".into(),
                status: CheckStatus::Error,
                message: format!(
                    "{}: cannot determine whether HEAD resolves: {}",
                    dir_name, e
                ),
                fixable: false,
                details: None,
            });
            wsp_core::progress::eprintln!(
                "  ✗ {}: cannot determine whether HEAD resolves: {}",
                dir_name,
                e
            );
            return false;
        }
    }

    checks.push(DoctorCheck {
        scope: scope.into(),
        check: "head-resolves".into(),
        status: CheckStatus::Error,
        message: format!(
            "{}: HEAD cannot be resolved; inspect the repository with `git status` before switching branches or removing the workspace",
            dir_name
        ),
        fixable: false,
        details: None,
    });
    wsp_core::progress::eprintln!(
        "  ✗ {}: HEAD cannot be resolved; inspect it with `git status` before switching branches or removing the workspace",
        dir_name
    );
    false
}

// ---------------------------------------------------------------------------
// Global check helpers
// ---------------------------------------------------------------------------

/// G2. Config version skew.
fn check_config_version(cfg: &config::Config, checks: &mut Vec<DoctorCheck>) {
    let _progress = wsp_core::progress::Progress::start("Checking config version");
    if let Err(err) = config::ensure_supported_version(cfg.version) {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "config-version".into(),
            status: CheckStatus::Warn,
            message: err.to_string(),
            fixable: false,
            details: Some(serde_json::json!({
                "config_version": cfg.version,
                "supported_version": config::CURRENT_CONFIG_VERSION,
            })),
        });
        wsp_core::progress::eprintln!("  ⚠ {err}");
    } else {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "config-version".into(),
            status: CheckStatus::Ok,
            message: format!("config version {}", cfg.version),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ config version {}", cfg.version);
    }
}

/// G3. Branch prefix not configured.
fn check_branch_prefix(cfg: &config::Config, checks: &mut Vec<DoctorCheck>) {
    let _progress = wsp_core::progress::Progress::start("Checking branch prefix");
    if cfg.branch_prefix.is_none() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "branch-prefix".into(),
            status: CheckStatus::Warn,
            message: "branch-prefix not set — workspace branches will use the workspace name as-is"
                .into(),
            // Not auto-fixable: requires user judgment (what username to use).
            // Actionable guidance is in the details JSON and the eprintln below.
            fixable: false,
            details: Some(serde_json::json!({
                "action": "wsp config set branch-prefix <your-github-username>",
                "tip": "run `wsp setup` to auto-detect your GitHub username via gh"
            })),
        });
        wsp_core::progress::eprintln!("  ⚠ branch-prefix not set");
        wsp_core::progress::eprintln!(
            "    Run `wsp setup` or: wsp config set branch-prefix <your-github-username>"
        );
    } else {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "branch-prefix".into(),
            status: CheckStatus::Ok,
            message: format!(
                "branch-prefix: {}",
                cfg.branch_prefix.as_deref().expect("checked is_some above")
            ),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!(
            "  ✓ branch-prefix: {}",
            cfg.branch_prefix.as_deref().expect("checked is_some above")
        );
    }
}

/// W1. Metadata version skew.
fn check_metadata_version(
    meta: &workspace::Metadata,
    ws_scope: &str,
    checks: &mut Vec<DoctorCheck>,
) {
    let _progress = wsp_core::progress::Progress::start("Checking workspace metadata version");
    if let Err(err) = workspace::ensure_supported_metadata_version(meta.version) {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "metadata-version".into(),
            status: CheckStatus::Warn,
            message: err.to_string(),
            fixable: false,
            details: Some(serde_json::json!({
                "metadata_version": meta.version,
                "supported_version": workspace::CURRENT_METADATA_VERSION,
            })),
        });
        wsp_core::progress::eprintln!("  ⚠ {err}");
    } else {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "metadata-version".into(),
            status: CheckStatus::Ok,
            message: format!("metadata version {}", meta.version),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ metadata version {}", meta.version);
    }
}

/// Captured registry URLs are workspace data; the live host registry is the
/// source for an explicit repair before the workspace is mounted elsewhere.
fn check_registry_snapshot(
    ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    cfg: &config::Config,
    ws_scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking workspace registry snapshot");
    let urls: std::collections::BTreeMap<String, String> = cfg
        .repos
        .iter()
        .map(|(identity, entry)| (identity.clone(), entry.url.clone()))
        .collect();
    let (status, message, fixable) = if meta.registry_urls == urls {
        (
            CheckStatus::Ok,
            format!("captured registry URLs match ({} repos)", urls.len()),
            false,
        )
    } else if fix {
        match filelock::with_metadata(ws_dir, |current| {
            current.registry_urls = urls;
            Ok(())
        }) {
            Ok(current) => {
                *fixed += 1;
                (
                    CheckStatus::Ok,
                    format!("captured {} registry URLs", current.registry_urls.len()),
                    true,
                )
            }
            Err(error) => (
                CheckStatus::Error,
                format!("failed to refresh captured registry URLs: {error}"),
                true,
            ),
        }
    } else {
        (
            CheckStatus::Warn,
            format!(
                "captured registry URLs differ from the host registry ({} captured, {} current); run `wsp doctor --fix` here before mounting the workspace in a sandbox",
                meta.registry_urls.len(),
                urls.len()
            ),
            true,
        )
    };
    wsp_core::progress::eprintln!(
        "  {} {message}",
        match status {
            CheckStatus::Ok => "✓",
            CheckStatus::Warn => "⚠",
            CheckStatus::Error => "✗",
        }
    );
    checks.push(DoctorCheck {
        scope: ws_scope.into(),
        check: "registry-snapshot".into(),
        status,
        message,
        fixable,
        details: None,
    });
}

/// G1. Orphaned mirrors — mirror dirs with no corresponding config entry.
fn check_orphaned_mirrors(
    paths: &Paths,
    cfg: &config::Config,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking orphaned mirrors");
    if !paths.mirrors_dir.exists() {
        return;
    }

    let mut orphaned = Vec::new();

    // Walk mirrors_dir/<host>/<owner>/<repo>.git
    let hosts = match fs::read_dir(&paths.mirrors_dir) {
        Ok(rd) => rd,
        Err(_) => return,
    };
    for host_entry in hosts.flatten() {
        if !host_entry.path().is_dir() {
            continue;
        }
        // Skip non-UTF8 dir names to avoid lossy conversion producing identity collisions
        let host = match host_entry.file_name().to_str() {
            Some(s) => s.to_string(),
            None => continue,
        };
        let owners = match fs::read_dir(host_entry.path()) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for owner_entry in owners.flatten() {
            if !owner_entry.path().is_dir() {
                continue;
            }
            let owner = match owner_entry.file_name().to_str() {
                Some(s) => s.to_string(),
                None => continue,
            };
            let repos = match fs::read_dir(owner_entry.path()) {
                Ok(rd) => rd,
                Err(_) => continue,
            };
            for repo_entry in repos.flatten() {
                let name = match repo_entry.file_name().to_str() {
                    Some(s) => s.to_string(),
                    None => continue,
                };
                if !name.ends_with(".git") || !repo_entry.path().is_dir() {
                    continue;
                }
                let repo = name.trim_end_matches(".git");
                let identity = format!("{}/{}/{}", host, owner, repo);
                if !cfg.repos.contains_key(&identity) {
                    orphaned.push((identity, repo_entry.path()));
                }
            }
        }
    }

    if orphaned.is_empty() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "orphaned-mirrors".into(),
            status: CheckStatus::Ok,
            message: "no orphaned mirrors".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ no orphaned mirrors");
    } else {
        for (identity, path) in &orphaned {
            let fixable = true;
            if fix {
                // Verify the path is still a real directory (not a symlink) to
                // narrow the TOCTOU window between scan and deletion.
                match fs::symlink_metadata(path) {
                    Ok(m) if m.file_type().is_symlink() => {
                        checks.push(DoctorCheck {
                            scope: "global".into(),
                            check: "orphaned-mirrors".into(),
                            status: CheckStatus::Warn,
                            message: format!(
                                "{}: orphaned mirror is a symlink, skipping removal",
                                identity
                            ),
                            fixable: false,
                            details: None,
                        });
                        wsp_core::progress::eprintln!(
                            "  ⚠ {}: orphaned mirror is a symlink, skipping removal",
                            identity
                        );
                        continue;
                    }
                    Err(_) => continue, // vanished between scan and fix
                    _ => {}
                }
                match fs::remove_dir_all(path) {
                    Ok(()) => {
                        checks.push(DoctorCheck {
                            scope: "global".into(),
                            check: "orphaned-mirrors".into(),
                            status: CheckStatus::Ok,
                            message: format!("{}: removed orphaned mirror", identity),
                            fixable,
                            details: None,
                        });
                        wsp_core::progress::eprintln!("  ✓ {}: removed orphaned mirror", identity);
                        *fixed += 1;
                        continue;
                    }
                    Err(e) => {
                        checks.push(DoctorCheck {
                            scope: "global".into(),
                            check: "orphaned-mirrors".into(),
                            status: CheckStatus::Warn,
                            message: format!(
                                "{}: orphaned mirror, removal failed: {}",
                                identity, e
                            ),
                            fixable,
                            details: None,
                        });
                        wsp_core::progress::eprintln!(
                            "  ⚠ {}: orphaned mirror, removal failed: {}",
                            identity,
                            e
                        );
                        continue;
                    }
                }
            }
            checks.push(DoctorCheck {
                scope: "global".into(),
                check: "orphaned-mirrors".into(),
                status: CheckStatus::Warn,
                message: format!("{}: mirror has no config entry", identity),
                fixable,
                details: None,
            });
            wsp_core::progress::eprintln!("  ⚠ {}: mirror has no config entry", identity);
        }
    }
}

/// G4. GC stale entries — entries past retention that should have been purged.
fn check_gc_stale_entries(
    paths: &Paths,
    cfg: &config::Config,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking expired removals");
    if !paths.gc_dir.exists() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "gc-stale-entries".into(),
            status: CheckStatus::Ok,
            message: "no gc entries".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ no gc entries");
        return;
    }

    let retention_days = cfg.retention_days();
    let cutoff = gc::expiry_cutoff(retention_days);

    let entries = match gc::list(&paths.gc_dir) {
        Ok(e) => e,
        Err(e) => {
            checks.push(DoctorCheck {
                scope: "global".into(),
                check: "gc-stale-entries".into(),
                status: CheckStatus::Warn,
                message: format!("failed to list gc entries: {}", e),
                fixable: false,
                details: None,
            });
            wsp_core::progress::eprintln!("  ⚠ failed to list gc entries: {}", e);
            return;
        }
    };

    let stale: Vec<_> = entries.iter().filter(|e| e.trashed_at < cutoff).collect();

    if stale.is_empty() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "gc-stale-entries".into(),
            status: CheckStatus::Ok,
            message: format!(
                "{} gc entries, none past {}-day retention",
                entries.len(),
                retention_days
            ),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!(
            "  ✓ {} gc entries, none past {}-day retention",
            entries.len(),
            retention_days
        );
    } else {
        let fixable = true;
        if fix {
            match gc::purge(&paths.gc_dir, retention_days) {
                Ok(removed) => {
                    let removed = removed.len();
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "gc-stale-entries".into(),
                        status: CheckStatus::Ok,
                        message: format!("purged {} stale gc entries", removed),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!("  ✓ purged {} stale gc entries", removed);
                    *fixed += 1;
                }
                Err(e) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "gc-stale-entries".into(),
                        status: CheckStatus::Warn,
                        message: format!("{} stale gc entries, purge failed: {e:#}", stale.len()),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!(
                        "  ⚠ {} stale gc entries, purge failed: {e:#}",
                        stale.len()
                    );
                }
            }
        } else {
            let names: Vec<_> = stale.iter().map(|e| e.name.as_str()).collect();
            checks.push(DoctorCheck {
                scope: "global".into(),
                check: "gc-stale-entries".into(),
                status: CheckStatus::Warn,
                message: format!(
                    "{} gc entries past {}-day retention",
                    stale.len(),
                    retention_days
                ),
                fixable,
                details: Some(serde_json::json!({ "stale_entries": names })),
            });
            wsp_core::progress::eprintln!(
                "  ⚠ {} gc entries past {}-day retention",
                stale.len(),
                retention_days
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Workspace-level check helpers
// ---------------------------------------------------------------------------

/// W2. Legacy wsp-mirror remote — stale remote from pre-v0.5.
fn check_legacy_wsp_mirror(
    clone_dir: &std::path::Path,
    dir_name: &str,
    scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking legacy mirror remotes");
    if !git::has_remote(clone_dir, "wsp-mirror") {
        return;
    }

    let fixable = true;
    if fix {
        match git::remove_remote(clone_dir, "wsp-mirror") {
            Ok(()) => {
                checks.push(DoctorCheck {
                    scope: scope.into(),
                    check: "legacy-wsp-mirror-remote".into(),
                    status: CheckStatus::Ok,
                    message: format!("{}: removed legacy wsp-mirror remote", dir_name),
                    fixable,
                    details: None,
                });
                wsp_core::progress::eprintln!("  ✓ {}: removed legacy wsp-mirror remote", dir_name);
                *fixed += 1;
            }
            Err(e) => {
                checks.push(DoctorCheck {
                    scope: scope.into(),
                    check: "legacy-wsp-mirror-remote".into(),
                    status: CheckStatus::Warn,
                    message: format!(
                        "{}: legacy wsp-mirror remote, removal failed: {}",
                        dir_name, e
                    ),
                    fixable,
                    details: None,
                });
                wsp_core::progress::eprintln!(
                    "  ⚠ {}: legacy wsp-mirror remote, removal failed: {}",
                    dir_name,
                    e
                );
            }
        }
    } else {
        checks.push(DoctorCheck {
            scope: scope.into(),
            check: "legacy-wsp-mirror-remote".into(),
            status: CheckStatus::Warn,
            message: format!("{}: has legacy wsp-mirror remote", dir_name),
            fixable,
            details: None,
        });
        wsp_core::progress::eprintln!("  ⚠ {}: has legacy wsp-mirror remote", dir_name);
    }
}

/// The clone's origin names a different repository than `.wsp.yaml` records.
/// The clone is the developer's space, so the repair moves the metadata to the
/// origin's identity rather than touching the clone. Returns the rewritten
/// metadata when the repair succeeded.
#[allow(clippy::too_many_arguments)]
fn check_identity_match(
    ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    identity: &str,
    clone_identity: &str,
    dir_name: &str,
    unregistered: bool,
    scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) -> Option<(workspace::Metadata, String)> {
    let status = if unregistered {
        CheckStatus::Error
    } else {
        CheckStatus::Warn
    };
    let details = serde_json::json!({
        "clone_identity": clone_identity,
        "metadata_identity": identity,
    });
    if meta.repos.contains_key(clone_identity) {
        let message = format!(
            "{}: origin URL resolves to {}, which is already a member of this workspace; \
             point origin back at {} or remove one of the two with `wsp repo rm`",
            dir_name, clone_identity, identity
        );
        wsp_core::progress::eprintln!("  ⚠ {}", message);
        checks.push(DoctorCheck {
            scope: scope.into(),
            check: "identity-match".into(),
            status,
            message,
            fixable: false,
            details: Some(details),
        });
        return None;
    }
    if fix {
        match workspace::rebind_to_origin(ws_dir, identity) {
            Ok((rebound, new_identity)) => {
                let message = format!(
                    "{}: updated .wsp.yaml from {} to {} to match origin",
                    dir_name, identity, new_identity
                );
                // The generated guidance lists members by identity.
                if let Err(error) = agentmd::update(ws_dir, &rebound) {
                    wsp_core::progress::eprintln!("  ⚠ AGENTS.md update failed: {}", error);
                }
                wsp_core::progress::eprintln!("  ✓ {}", message);
                checks.push(DoctorCheck {
                    scope: scope.into(),
                    check: "identity-match".into(),
                    status: CheckStatus::Ok,
                    message,
                    fixable: true,
                    details: Some(details),
                });
                *fixed += 1;
                return Some((rebound, new_identity));
            }
            Err(error) => {
                let message = format!(
                    "{}: identity mismatch (origin={}, metadata={}), fix failed: {}",
                    dir_name, clone_identity, identity, error
                );
                wsp_core::progress::eprintln!("  ⚠ {}", message);
                checks.push(DoctorCheck {
                    scope: scope.into(),
                    check: "identity-match".into(),
                    status,
                    message,
                    fixable: true,
                    details: Some(details),
                });
                return None;
            }
        }
    }
    checks.push(DoctorCheck {
        scope: scope.into(),
        check: "identity-match".into(),
        status,
        message: format!(
            "{}: origin URL resolves to {} but .wsp.yaml says {}; \
             run `wsp doctor --fix` to record {} for this clone",
            dir_name, clone_identity, identity, clone_identity
        ),
        fixable: true,
        details: Some(details),
    });
    wsp_core::progress::eprintln!(
        "  ⚠ {}: identity mismatch (origin={}, metadata={})",
        dir_name,
        clone_identity,
        identity
    );
    wsp_core::progress::eprintln!(
        "      fix: `wsp doctor --fix` records {} for this clone",
        clone_identity
    );
    None
}

/// W7. In-progress git operation — interrupted rebase or merge.
fn check_in_progress_op(
    clone_dir: &std::path::Path,
    dir_name: &str,
    scope: &str,
    checks: &mut Vec<DoctorCheck>,
) {
    let _progress = wsp_core::progress::Progress::start("Checking interrupted Git operations");
    if let Some(op) = git::in_progress_op(clone_dir) {
        let (op_name, hint) = match op {
            git::InProgressOp::Rebase => (
                "rebase",
                "run `git rebase --continue` or `git rebase --abort`",
            ),
            git::InProgressOp::Merge => {
                ("merge", "run `git merge --continue` or `git merge --abort`")
            }
        };
        checks.push(DoctorCheck {
            scope: scope.into(),
            check: "in-progress-git-op".into(),
            status: CheckStatus::Warn,
            message: format!(
                "{}: interrupted {} in progress — {}",
                dir_name, op_name, hint
            ),
            fixable: false,
            details: Some(serde_json::json!({ "operation": op_name, "hint": hint })),
        });
        wsp_core::progress::eprintln!("  ⚠ {}: interrupted {} in progress", dir_name, op_name);
        wsp_core::progress::eprintln!("      {}", hint);
    }
}

/// W4. Stale dirs map — orphaned entries in dirs collision map.
fn check_stale_dirs_map(
    ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    ws_scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress =
        wsp_core::progress::Progress::start("Checking stale repository directory mappings");
    let stale_entries: Vec<String> = meta
        .dirs
        .keys()
        .filter(|identity| !meta.repos.contains_key(*identity))
        .cloned()
        .collect();

    if stale_entries.is_empty() {
        return;
    }

    let fixable = true;
    if fix {
        match wsp_core::filelock::with_metadata(ws_dir, |m| {
            m.dirs.retain(|identity, _| m.repos.contains_key(identity));
            Ok(())
        }) {
            Ok(_) => {
                checks.push(DoctorCheck {
                    scope: ws_scope.into(),
                    check: "stale-dirs-map".into(),
                    status: CheckStatus::Ok,
                    message: format!("removed {} stale dirs entries", stale_entries.len()),
                    fixable,
                    details: None,
                });
                wsp_core::progress::eprintln!(
                    "  ✓ removed {} stale dirs entries",
                    stale_entries.len()
                );
                *fixed += 1;
            }
            Err(e) => {
                checks.push(DoctorCheck {
                    scope: ws_scope.into(),
                    check: "stale-dirs-map".into(),
                    status: CheckStatus::Warn,
                    message: format!(
                        "{} stale dirs entries, fix failed: {}",
                        stale_entries.len(),
                        e
                    ),
                    fixable,
                    details: Some(serde_json::json!({ "identities": stale_entries })),
                });
                wsp_core::progress::eprintln!(
                    "  ⚠ {} stale dirs entries, fix failed: {}",
                    stale_entries.len(),
                    e
                );
            }
        }
    } else {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "stale-dirs-map".into(),
            status: CheckStatus::Warn,
            message: format!(
                "{} dirs entries for repos no longer in workspace",
                stale_entries.len()
            ),
            fixable,
            details: Some(serde_json::json!({ "identities": stale_entries })),
        });
        wsp_core::progress::eprintln!(
            "  ⚠ {} dirs entries for repos no longer in workspace",
            stale_entries.len()
        );
    }
}

/// Workspace membership does not require registration in the host registry.
#[allow(clippy::too_many_arguments)]
fn check_unregistered_repos(
    _ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    cfg: &config::Config,
    _paths: &Paths,
    ws_scope: &str,
    _fix: bool,
    checks: &mut Vec<DoctorCheck>,
    _fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking unregistered repos");
    let unregistered: Vec<&str> = meta
        .repos
        .keys()
        .filter(|identity| !cfg.repos.contains_key(identity.as_str()))
        .map(String::as_str)
        .collect();
    let message = if unregistered.is_empty() {
        "all workspace repos are in global registry".to_string()
    } else {
        format!(
            "{} workspace-local repo(s) use their clone's origin; registration is optional",
            unregistered.len()
        )
    };
    wsp_core::progress::eprintln!("  ✓ {}", message);
    checks.push(DoctorCheck {
        scope: ws_scope.into(),
        check: "unregistered-repos".into(),
        status: CheckStatus::Ok,
        message,
        fixable: false,
        details: Some(serde_json::json!({ "identities": unregistered })),
    });
}

/// W16. Every bundled skill under `.claude/skills` and `.agents/skills` is the
/// stub this binary writes. A workspace created by an older wsp holds full-text
/// copies, or none under `.agents`, until guidance is regenerated. `--fix`
/// replaces missing files and unmodified copies; an edited file is reported and
/// left as it is.
fn check_skill_files(
    ws_dir: &std::path::Path,
    ws_scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking workspace skills");
    let found = agentmd::skill_file_problems(ws_dir);
    if found.is_empty() {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "skill-files".into(),
            status: CheckStatus::Ok,
            message: "skill files point at wsp skill show".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ skill files point at wsp skill show");
        return;
    }

    let paths_with = |want: agentmd::SkillFileProblem,
                      found: &[(String, agentmd::SkillFileProblem)]|
     -> Vec<String> {
        found
            .iter()
            .filter(|(_, p)| *p == want)
            .map(|(path, _)| path.clone())
            .collect()
    };
    let missing = paths_with(agentmd::SkillFileProblem::Missing, &found);
    let copies = paths_with(agentmd::SkillFileProblem::Copy, &found);
    let repairable = missing.len() + copies.len();

    if fix && repairable > 0 {
        match agentmd::repair_skill_files(ws_dir) {
            Ok(written) => {
                *fixed += 1;
                wsp_core::progress::eprintln!(
                    "  ✓ rewrote {} skill file{} as stubs",
                    written.len(),
                    if written.len() == 1 { "" } else { "s" }
                );
            }
            Err(e) => {
                wsp_core::progress::eprintln!("  ⚠ skill files need rewriting, fix failed: {e:#}");
            }
        }
    }

    // Re-read after any repair, so the report describes what is left.
    let remaining = agentmd::skill_file_problems(ws_dir);
    let missing = paths_with(agentmd::SkillFileProblem::Missing, &remaining);
    let copies = paths_with(agentmd::SkillFileProblem::Copy, &remaining);
    let edited = paths_with(agentmd::SkillFileProblem::Edited, &remaining);
    let details = serde_json::json!({
        "missing": missing,
        "not_stub": copies,
        "edited": edited,
    });

    let problems: Vec<String> = missing
        .iter()
        .map(|path| format!("{path} missing"))
        .chain(
            copies
                .iter()
                .map(|path| format!("{path} is an unedited copy of an older skill")),
        )
        .chain(
            edited
                .iter()
                .map(|path| format!("{path} is edited, left unchanged")),
        )
        .collect();

    if remaining.is_empty() {
        let message = if fix {
            format!(
                "rewrote {} skill file{} as stubs",
                found.len(),
                if found.len() == 1 { "" } else { "s" }
            )
        } else {
            "skill files point at wsp skill show".into()
        };
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "skill-files".into(),
            status: CheckStatus::Ok,
            message,
            fixable: false,
            details: Some(details),
        });
        return;
    }

    for p in &problems {
        wsp_core::progress::eprintln!("  ⚠ {p}");
    }
    checks.push(DoctorCheck {
        scope: ws_scope.into(),
        check: "skill-files".into(),
        status: CheckStatus::Warn,
        message: problems.join("; "),
        fixable: !missing.is_empty() || !copies.is_empty(),
        details: Some(details),
    });
}

/// W9. AGENTS.md / CLAUDE.md validity.
fn check_agents_md_valid(
    ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    ws_scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking workspace guidance");
    let agents_path = ws_dir.join("AGENTS.md");
    let claude_path = ws_dir.join("CLAUDE.md");

    let mut problems = Vec::new();

    // Check AGENTS.md markers
    if agents_path.exists() {
        match fs::read_to_string(&agents_path) {
            Ok(content) => {
                if !content.contains(agentmd::MARKER_BEGIN)
                    || !content.contains(agentmd::MARKER_END)
                {
                    problems.push("AGENTS.md missing wsp markers");
                }
            }
            Err(_) => {
                problems.push("AGENTS.md unreadable");
            }
        }
    } else {
        problems.push("AGENTS.md missing");
    }

    // A custom file with an import is valid, but remains user-owned.
    let mut claude_fixable = true;
    match fs::symlink_metadata(&claude_path) {
        Ok(m) if m.file_type().is_symlink() => {
            claude_fixable = fs::read_link(&claude_path)
                .is_ok_and(|target| target == std::path::Path::new("AGENTS.md"));
            problems.push("CLAUDE.md should be a regular file importing @AGENTS.md");
        }
        Ok(_) => match fs::read_to_string(&claude_path) {
            Ok(content) if content.lines().any(|line| line.trim() == "@AGENTS.md") => {}
            _ => {
                claude_fixable = false;
                problems.push("user-owned CLAUDE.md must import @AGENTS.md");
            }
        },
        Err(_) => {
            if agents_path.exists() {
                problems.push("CLAUDE.md missing (should import @AGENTS.md)");
            }
        }
    }

    if problems.is_empty() {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "agents-md-valid".into(),
            status: CheckStatus::Ok,
            message: "AGENTS.md and CLAUDE.md are valid".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ AGENTS.md and CLAUDE.md are valid");
    } else {
        let fixable = claude_fixable;
        if fix && fixable {
            match agentmd::update(ws_dir, meta) {
                Ok(()) => {
                    checks.push(DoctorCheck {
                        scope: ws_scope.into(),
                        check: "agents-md-valid".into(),
                        status: CheckStatus::Ok,
                        message: "regenerated AGENTS.md and CLAUDE.md".into(),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!("  ✓ regenerated AGENTS.md and CLAUDE.md");
                    *fixed += 1;
                }
                Err(e) => {
                    checks.push(DoctorCheck {
                        scope: ws_scope.into(),
                        check: "agents-md-valid".into(),
                        status: CheckStatus::Warn,
                        message: format!("AGENTS.md/CLAUDE.md issues, fix failed: {}", e),
                        fixable,
                        details: Some(serde_json::json!({ "problems": problems })),
                    });
                    wsp_core::progress::eprintln!(
                        "  ⚠ AGENTS.md/CLAUDE.md issues, fix failed: {}",
                        e
                    );
                }
            }
        } else {
            checks.push(DoctorCheck {
                scope: ws_scope.into(),
                check: "agents-md-valid".into(),
                status: CheckStatus::Warn,
                message: problems.join("; "),
                fixable,
                details: Some(serde_json::json!({ "problems": problems })),
            });
            for p in &problems {
                wsp_core::progress::eprintln!("  ⚠ {}", p);
            }
        }
    }
}

/// G3. Workspaces dir exists.
fn check_workspaces_dir_exists(
    paths: &Paths,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking workspace directory");
    if paths.workspaces_dir.exists() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "workspaces-dir-exists".into(),
            status: CheckStatus::Ok,
            message: format!("workspaces dir exists: {}", paths.workspaces_dir.display()),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!(
            "  ✓ workspaces dir exists: {}",
            paths.workspaces_dir.display()
        );
    } else {
        let fixable = true;
        if fix {
            match fs::create_dir_all(&paths.workspaces_dir) {
                Ok(()) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "workspaces-dir-exists".into(),
                        status: CheckStatus::Ok,
                        message: format!(
                            "created workspaces dir: {}",
                            paths.workspaces_dir.display()
                        ),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!(
                        "  ✓ created workspaces dir: {}",
                        paths.workspaces_dir.display()
                    );
                    *fixed += 1;
                }
                Err(e) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "workspaces-dir-exists".into(),
                        status: CheckStatus::Error,
                        message: format!("failed to create workspaces dir: {}", e),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!("  ✗ failed to create workspaces dir: {}", e);
                }
            }
        } else {
            checks.push(DoctorCheck {
                scope: "global".into(),
                check: "workspaces-dir-exists".into(),
                status: CheckStatus::Error,
                message: format!("workspaces dir missing: {}", paths.workspaces_dir.display()),
                fixable,
                details: None,
            });
            wsp_core::progress::eprintln!(
                "  ✗ workspaces dir missing: {}",
                paths.workspaces_dir.display()
            );
        }
    }
}

/// G12. Clones can hardlink to mirrors.
///
/// `wsp new` hardlinks clone objects from the mirror when possible, and `wsp rm`
/// renames into the gc dir; mirrors and gc both live under the data dir, while
/// `workspaces_dir` is user-configurable. When hardlinks between the two do not
/// work, every workspace stores a full copy of its git objects and `wsp rm`
/// degrades to copy-then-delete.
///
/// Guidance only, never fixable: relocating a multi-GB object store is not
/// something `--fix` should do on a user's behalf.
fn check_workspaces_hardlinkable(paths: &Paths, checks: &mut Vec<DoctorCheck>) {
    let _progress = wsp_core::progress::Progress::start("Checking mirror hardlink support");
    // Probed from the data dir rather than from `mirrors_dir`, which is the
    // directory clones actually link from: `mirrors_dir` is always
    // `data_dir/mirrors`, so the answer is the same, and it does not exist until
    // the first repo is registered — which is exactly when someone configuring
    // an external `workspaces_dir` most needs to hear this.
    let data_dir = paths.data_dir();
    if !paths.workspaces_dir.is_dir() || !data_dir.is_dir() {
        // Nothing to probe, and `workspaces-dir-exists` has already reported the
        // missing directory. A probe here would only restate it.
        return;
    }

    let (status, message, details) = match git::probe_hardlinks(data_dir, &paths.workspaces_dir) {
        Ok(Hardlinks::Supported) => {
            wsp_core::progress::eprintln!("  ✓ clones can hardlink to mirrors");
            (
                CheckStatus::Ok,
                "clones can hardlink to mirrors".to_string(),
                None,
            )
        }
        Ok(Hardlinks::Unsupported(e)) => {
            wsp_core::progress::eprintln!(
                "  ⚠ cannot hardlink between the wsp data dir and workspaces_dir"
            );
            wsp_core::progress::eprintln!("      data dir:       {}", data_dir.display());
            wsp_core::progress::eprintln!(
                "      workspaces_dir: {}",
                paths.workspaces_dir.display()
            );
            wsp_core::progress::eprintln!("      probe failed:   {}", e);
            wsp_core::progress::eprintln!(
                "      - clones cannot hardlink to mirrors, so each workspace stores a"
            );
            wsp_core::progress::eprintln!("        full copy of its git objects");
            wsp_core::progress::eprintln!(
                "      - `wsp rm` falls back to copy-then-delete instead of an atomic"
            );
            wsp_core::progress::eprintln!(
                "        rename, widening the window where a failure leaves a partial"
            );
            wsp_core::progress::eprintln!("        removal");
            wsp_core::progress::eprintln!(
                "      colocate them on one filesystem to avoid both, or accept the"
            );
            wsp_core::progress::eprintln!("      tradeoff if the workspace location is deliberate");
            (
                CheckStatus::Warn,
                format!(
                    "cannot hardlink from the wsp data dir ({}) into workspaces_dir ({}): \
                     {} — clones store a full copy of their git objects instead of \
                     sharing the mirror's, and `wsp rm` cannot rename into the gc dir",
                    data_dir.display(),
                    paths.workspaces_dir.display(),
                    e
                ),
                Some(serde_json::json!({
                    "data_dir": data_dir.display().to_string(),
                    "workspaces_dir": paths.workspaces_dir.display().to_string(),
                    "error": e.to_string(),
                })),
            )
        }
        Err(e) => {
            wsp_core::progress::eprintln!(
                "  ⚠ could not check whether clones can hardlink to mirrors: {}",
                e
            );
            (
                CheckStatus::Warn,
                format!(
                    "could not check whether clones can hardlink to mirrors: {}",
                    e
                ),
                Some(serde_json::json!({
                    "data_dir": data_dir.display().to_string(),
                    "workspaces_dir": paths.workspaces_dir.display().to_string(),
                })),
            )
        }
    };

    checks.push(DoctorCheck {
        scope: "global".into(),
        check: "workspaces-hardlinkable".into(),
        status,
        message,
        fixable: false,
        details,
    });
}

/// G5. GC orphaned entries — dirs in gc/ without valid metadata.
fn check_gc_orphaned_entries(
    paths: &Paths,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking orphaned removals");
    if !paths.gc_dir.exists() {
        return;
    }

    let mut orphaned = Vec::new();
    if let Ok(entries) = fs::read_dir(&paths.gc_dir) {
        for item in entries.flatten() {
            let path = item.path();
            if !path.is_dir() {
                continue;
            }
            let meta_path = path.join(".wsp-gc.yaml");
            let is_orphaned = if meta_path.exists() {
                // Metadata exists but might be corrupt
                match fs::read_to_string(&meta_path) {
                    Ok(data) => serde_yaml_ng::from_str::<gc::GcEntry>(&data).is_err(),
                    Err(_) => true,
                }
            } else {
                true
            };
            if is_orphaned {
                orphaned.push(path);
            }
        }
    }

    if orphaned.is_empty() {
        return;
    }

    for path in orphaned {
        let display = path.display().to_string();
        let reconstructed = gc::reconstruct_entry(paths, &path);
        match reconstructed {
            Ok(entry) if fix => match gc::repair_entry(&path, &entry) {
                Ok(_) => {
                    *fixed += 1;
                    let message = format!("repaired gc metadata for {}", entry.name);
                    wsp_core::progress::eprintln!("  ✓ {}", message);
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "gc-orphaned-entries".into(),
                        status: CheckStatus::Ok,
                        message,
                        fixable: true,
                        details: Some(serde_json::json!({ "path": display })),
                    });
                }
                Err(error) => {
                    let guidance =
                        "fix the reported filesystem error and run `wsp doctor --fix` again";
                    wsp_core::progress::eprintln!("  ⚠ {}: {}", display, error);
                    wsp_core::progress::eprintln!("      {}", guidance);
                    checks.push(gc_orphaned_check(display, error, guidance, true));
                }
            },
            Ok(entry) => {
                let message = format!("{} has repairable gc metadata", display);
                wsp_core::progress::eprintln!("  ⚠ {}", message);
                checks.push(DoctorCheck {
                    scope: "global".into(),
                    check: "gc-orphaned-entries".into(),
                    status: CheckStatus::Warn,
                    message,
                    fixable: true,
                    details: Some(serde_json::json!({
                        "path": display,
                        "workspace": entry.name,
                    })),
                });
            }
            Err(error) => {
                let guidance = "inspect the workspace files, then recover them manually or remove the directory";
                wsp_core::progress::eprintln!("  ⚠ {}: {}", display, error);
                wsp_core::progress::eprintln!("      {}", guidance);
                checks.push(gc_orphaned_check(display, error, guidance, false));
            }
        }
    }
}

fn gc_orphaned_check(
    path: String,
    error: anyhow::Error,
    guidance: &str,
    fixable: bool,
) -> DoctorCheck {
    DoctorCheck {
        scope: "global".into(),
        check: "gc-orphaned-entries".into(),
        status: CheckStatus::Warn,
        message: format!("{} has invalid gc metadata: {}", path, error),
        fixable,
        details: Some(serde_json::json!({
            "path": path,
            "error": error.to_string(),
            "guidance": guidance,
        })),
    }
}

/// G6. GC disk usage — informational.
fn check_gc_disk_usage(paths: &Paths, checks: &mut Vec<DoctorCheck>) {
    let _progress = wsp_core::progress::Progress::start("Measuring removed workspace disk usage");
    if !paths.gc_dir.exists() {
        return;
    }

    let total_bytes = wsp_core::dir_size(&paths.gc_dir);
    let human = crate::output::format_bytes(total_bytes);

    checks.push(DoctorCheck {
        scope: "global".into(),
        check: "gc-disk-usage".into(),
        status: CheckStatus::Ok,
        message: format!("gc disk usage: {}", human),
        fixable: false,
        details: Some(serde_json::json!({ "bytes": total_bytes })),
    });
    wsp_core::progress::eprintln!("  ✓ gc disk usage: {}", human);
}

/// Registered local repositories exist where their URL says they do.
///
/// A moved or deleted source makes every fetch fail while workspaces keep
/// working from the mirror, so it is reported rather than left to surface as a
/// per-repo fetch error. Not fixable: the new location is the user's to name.
fn check_local_repo_paths(cfg: &config::Config, checks: &mut Vec<DoctorCheck>) {
    let _progress = wsp_core::progress::Progress::start("Checking local repository paths");
    let local: Vec<(&String, &String)> = cfg
        .repos
        .iter()
        .filter(|(_, entry)| giturl::is_local(&entry.url))
        .map(|(identity, entry)| (identity, &entry.url))
        .collect();
    if local.is_empty() {
        return;
    }
    let missing: Vec<_> = local
        .iter()
        .filter(|(_, url)| !std::path::Path::new(url.as_str()).is_dir())
        .collect();
    if missing.is_empty() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "local-repo-missing".into(),
            status: CheckStatus::Ok,
            message: format!("{} local repo path(s) present", local.len()),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ {} local repo path(s) present", local.len());
        return;
    }
    for (identity, url) in missing {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "local-repo-missing".into(),
            status: CheckStatus::Warn,
            message: format!(
                "{identity}: local repo path missing: {url} — if it moved, run \
                 `wsp registry rm {identity}` then `wsp registry add <new path>`, set \
                 `git remote set-url origin <new path>` in each clone and run \
                 `wsp doctor --fix` in its workspace; if it is gone, `wsp registry rm {identity}`"
            ),
            fixable: false,
            details: Some(serde_json::json!({ "identity": identity, "path": url })),
        });
        wsp_core::progress::eprintln!(
            "  ⚠ {}: local repo path missing: {}",
            giturl::display_identity(identity),
            url
        );
        wsp_core::progress::eprintln!(
            "      moved: `wsp registry rm {}`, `wsp registry add <new path>`, then \
             `git remote set-url origin <new path>` in each clone and `wsp doctor --fix` in its workspace",
            identity
        );
    }
}

/// G7. Template repos parseable — all repo URLs in templates parse via giturl.
fn check_template_repos_parseable(paths: &Paths, checks: &mut Vec<DoctorCheck>) {
    let _progress = wsp_core::progress::Progress::start("Checking template repository URLs");
    let names = match template::list(&paths.templates_dir) {
        Ok(n) => n,
        Err(_) => return, // No templates dir
    };
    if names.is_empty() {
        return;
    }

    let mut bad = Vec::new();
    for name in &names {
        if let Ok(tmpl) = template::load(&paths.templates_dir, name) {
            for repo in &tmpl.repos {
                if giturl::parse(&repo.url).is_err() {
                    bad.push(format!("{}:{}", name, repo.url));
                }
            }
        }
    }

    if bad.is_empty() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "template-repos-parseable".into(),
            status: CheckStatus::Ok,
            message: format!("{} template(s) have valid repo URLs", names.len()),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ {} template(s) have valid repo URLs", names.len());
    } else {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "template-repos-parseable".into(),
            status: CheckStatus::Warn,
            message: format!(
                "{} template repo URL(s) failed to parse — \
                 edit with `wsp template repo <name> add/rm`",
                bad.len()
            ),
            fixable: false,
            details: Some(serde_json::json!({ "invalid_urls": bad })),
        });
        wsp_core::progress::eprintln!("  ⚠ {} template repo URL(s) failed to parse", bad.len());
        for b in &bad {
            wsp_core::progress::eprintln!("      {}", b);
        }
        wsp_core::progress::eprintln!("      fix: `wsp template repo <name> add/rm`");
    }
}

/// G8. Template repos registered — template repos have corresponding mirrors.
fn check_template_repos_registered(
    paths: &Paths,
    cfg: &config::Config,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress =
        wsp_core::progress::Progress::start("Checking template repository registration");
    let names = match template::list(&paths.templates_dir) {
        Ok(n) => n,
        Err(_) => return,
    };
    if names.is_empty() {
        return;
    }

    // Collect unregistered repos with their parsed URL info for fixing
    let mut unregistered: Vec<(String, giturl::Parsed, String)> = Vec::new();
    let mut unregistered_labels = Vec::new();
    for name in &names {
        if let Ok(tmpl) = template::load(&paths.templates_dir, name) {
            for repo in &tmpl.repos {
                if let Ok(parsed) = giturl::parse(&repo.url) {
                    let identity = parsed.identity();
                    if !cfg.repos.contains_key(&identity) {
                        unregistered_labels.push(format!("{}:{}", name, identity));
                        unregistered.push((identity, parsed, repo.url.clone()));
                    }
                }
            }
        }
    }

    if unregistered.is_empty() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "template-repos-registered".into(),
            status: CheckStatus::Ok,
            message: "all template repos have mirrors".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ all template repos have mirrors");
    } else {
        let fixable = true;
        if fix {
            // Clone missing mirrors
            let mut clone_failures = Vec::new();
            for (identity, parsed, url) in &unregistered {
                if !mirror::exists(&paths.mirrors_dir, parsed) {
                    wsp_core::progress::eprintln!(
                        "  ⚠ {}: not in registry, cloning {}...",
                        identity,
                        url
                    );
                    if let Err(e) = mirror::clone(&paths.mirrors_dir, parsed, url) {
                        clone_failures.push(format!("{}: {}", identity, e));
                    }
                }
            }

            if !clone_failures.is_empty() {
                checks.push(DoctorCheck {
                    scope: "global".into(),
                    check: "template-repos-registered".into(),
                    status: CheckStatus::Warn,
                    message: format!(
                        "{} template repo(s) failed to clone mirrors",
                        clone_failures.len()
                    ),
                    fixable,
                    details: Some(serde_json::json!({ "failures": clone_failures })),
                });
                wsp_core::progress::eprintln!(
                    "  ⚠ {} template repo(s) failed to clone mirrors",
                    clone_failures.len()
                );
                return;
            }

            // Register under lock
            let to_register: Vec<(String, String)> = unregistered
                .iter()
                .map(|(id, _, url)| (id.clone(), url.clone()))
                .collect();
            match filelock::with_config(&paths.config_path, |locked_cfg| {
                for (identity, url) in &to_register {
                    if !locked_cfg.repos.contains_key(identity) {
                        locked_cfg.repos.insert(
                            identity.clone(),
                            config::RepoEntry {
                                url: url.clone(),
                                added: chrono::Utc::now(),
                                setup_commands: None,
                                extra: Default::default(),
                            },
                        );
                    }
                }
                Ok(())
            }) {
                Ok(_) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "template-repos-registered".into(),
                        status: CheckStatus::Ok,
                        message: format!(
                            "registered {} template repo(s): {}",
                            unregistered.len(),
                            unregistered
                                .iter()
                                .map(|(id, _, _)| id.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!(
                        "  ✓ registered {} template repo(s): {}",
                        unregistered.len(),
                        unregistered
                            .iter()
                            .map(|(id, _, _)| id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    *fixed += 1;
                }
                Err(e) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "template-repos-registered".into(),
                        status: CheckStatus::Warn,
                        message: format!("failed to register template repos: {}", e),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!("  ⚠ failed to register template repos: {}", e);
                }
            }
            return;
        }
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "template-repos-registered".into(),
            status: CheckStatus::Warn,
            message: format!("{} template repo(s) not in registry", unregistered.len()),
            fixable,
            details: Some(serde_json::json!({ "unregistered": unregistered_labels })),
        });
        wsp_core::progress::eprintln!(
            "  ⚠ {} template repo(s) not in registry: {}",
            unregistered.len(),
            unregistered
                .iter()
                .map(|(id, _, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

/// G11. Deprecated config keys — old-format keys that should be migrated.
///
/// Detects: `experimental` section present, or raw YAML has `git_config`/`language_integrations`.
/// Fix: load config via `Config::load_from()` (applies migration) → save via `save_to()`.
/// The serde `rename` + `skip_serializing` attributes do the rewriting automatically.
fn check_deprecated_config_keys(
    paths: &Paths,
    cfg: &config::Config,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking deprecated config keys");
    // Check for deprecated keys by reading raw YAML
    let mut deprecated: Vec<String> = Vec::new();

    if cfg.experimental.is_some() {
        deprecated.push("experimental".into());
    }

    // Check raw YAML for old field names (git_config, language_integrations)
    if let Ok(raw) = std::fs::read_to_string(&paths.config_path) {
        if raw.contains("git_config:") {
            deprecated.push("git_config (use git)".into());
        }
        if raw.contains("language_integrations:") {
            deprecated.push("language_integrations (use lang)".into());
        }
    }

    if deprecated.is_empty() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "deprecated-config-keys".into(),
            status: CheckStatus::Ok,
            message: "no deprecated config keys".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ no deprecated config keys");
    } else {
        let fixable = true;
        if fix {
            // Load under lock (applies migration), save writes new format.
            // Using with_config avoids TOCTOU with concurrent `wsp config set`.
            match filelock::with_config(&paths.config_path, |_cfg| Ok(())) {
                Ok(_) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "deprecated-config-keys".into(),
                        status: CheckStatus::Ok,
                        message: format!(
                            "migrated deprecated config keys: {}",
                            deprecated.join(", ")
                        ),
                        fixable,
                        details: Some(serde_json::json!({ "migrated": deprecated })),
                    });
                    wsp_core::progress::eprintln!(
                        "  ✓ migrated deprecated config keys: {}",
                        deprecated.join(", ")
                    );
                    *fixed += 1;
                    return;
                }
                Err(e) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "deprecated-config-keys".into(),
                        status: CheckStatus::Warn,
                        message: format!("deprecated config keys, migration failed: {}", e),
                        fixable,
                        details: Some(serde_json::json!({ "deprecated": deprecated })),
                    });
                    wsp_core::progress::eprintln!(
                        "  ⚠ deprecated config keys, migration failed: {}",
                        e
                    );
                    return;
                }
            }
        }
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "deprecated-config-keys".into(),
            status: CheckStatus::Warn,
            message: format!(
                "deprecated config keys found: {} (run wsp doctor --fix to migrate)",
                deprecated.join(", ")
            ),
            fixable,
            details: Some(serde_json::json!({ "deprecated": deprecated })),
        });
        wsp_core::progress::eprintln!("  ⚠ deprecated config keys: {}", deprecated.join(", "));
    }
}

/// W5. Missing dirs map — collision disambiguation needed but absent.
fn check_missing_dirs_map(
    _ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    ws_scope: &str,
    _fix: bool,
    checks: &mut Vec<DoctorCheck>,
    _fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking repository directory mappings");
    // Persisted mappings are authoritative. Asymmetric and formerly colliding
    // layouts remain valid after members are added or removed.
    let mut owners = std::collections::BTreeMap::new();
    let mut conflicts = Vec::new();
    for identity in meta.repos.keys() {
        match meta.dir_name(identity) {
            Ok(dir) => {
                if let Some(previous) = owners.insert(dir.clone(), identity) {
                    conflicts.push(format!("{} and {} both map to {}", previous, identity, dir));
                }
            }
            Err(error) => conflicts.push(format!("{}: {}", identity, error)),
        }
    }
    if conflicts.is_empty() {
        return;
    }
    checks.push(DoctorCheck {
        scope: ws_scope.into(),
        check: "missing-dirs-map".into(),
        status: CheckStatus::Warn,
        message: "ambiguous directory mappings; inspect clone origins and correct .wsp.yaml dirs before continuing".into(),
        fixable: false,
        details: Some(serde_json::json!({ "conflicts": conflicts, "actual": meta.dirs })),
    });
    wsp_core::progress::eprintln!(
        "  ⚠ ambiguous directory mappings; inspect clone origins and correct .wsp.yaml dirs"
    );
}

/// G10. Global wspignore defaults — check for expected default patterns.
fn check_wspignore_defaults(
    paths: &Paths,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking workspace ignore defaults");
    let wspignore_path = paths.data_dir().join("wspignore");
    if !wspignore_path.exists() {
        // ensure_global_wspignore will create it on next command; not an issue
        return;
    }

    let content = match fs::read_to_string(&wspignore_path) {
        Ok(c) => c,
        Err(_) => return,
    };

    // Check that each non-comment, non-empty line from DEFAULT_WSPIGNORE is present
    // Uses line-based matching to avoid substring false positives
    let content_lines: Vec<&str> = content.lines().map(|l| l.trim()).collect();
    let expected: Vec<&str> = workspace::DEFAULT_WSPIGNORE
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .collect();

    let missing: Vec<&&str> = expected
        .iter()
        .filter(|p| !content_lines.contains(&p.trim()))
        .collect();

    if missing.is_empty() {
        checks.push(DoctorCheck {
            scope: "global".into(),
            check: "wspignore-defaults".into(),
            status: CheckStatus::Ok,
            message: "global wspignore has all default patterns".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ global wspignore has all default patterns");
    } else {
        let fixable = true;
        if fix {
            // Append missing patterns
            let mut append = String::new();
            append.push_str("\n# Added by wsp doctor --fix\n");
            for pattern in &missing {
                append.push_str(pattern);
                append.push('\n');
            }
            match std::fs::OpenOptions::new()
                .append(true)
                .open(&wspignore_path)
            {
                Ok(mut f) => {
                    use std::io::Write;
                    if f.write_all(append.as_bytes()).is_ok() {
                        checks.push(DoctorCheck {
                            scope: "global".into(),
                            check: "wspignore-defaults".into(),
                            status: CheckStatus::Ok,
                            message: format!(
                                "appended {} missing default pattern(s) to wspignore",
                                missing.len()
                            ),
                            fixable,
                            details: None,
                        });
                        wsp_core::progress::eprintln!(
                            "  ✓ appended {} missing default pattern(s) to wspignore",
                            missing.len()
                        );
                        *fixed += 1;
                    } else {
                        checks.push(DoctorCheck {
                            scope: "global".into(),
                            check: "wspignore-defaults".into(),
                            status: CheckStatus::Warn,
                            message: "wspignore missing defaults, write failed".into(),
                            fixable,
                            details: None,
                        });
                        wsp_core::progress::eprintln!(
                            "  ⚠ wspignore missing defaults, write failed"
                        );
                    }
                }
                Err(_) => {
                    checks.push(DoctorCheck {
                        scope: "global".into(),
                        check: "wspignore-defaults".into(),
                        status: CheckStatus::Warn,
                        message: "wspignore missing defaults, could not open file".into(),
                        fixable,
                        details: None,
                    });
                    wsp_core::progress::eprintln!(
                        "  ⚠ wspignore missing defaults, could not open file"
                    );
                }
            }
        } else {
            let missing_strs: Vec<&str> = missing.iter().map(|s| **s).collect();
            checks.push(DoctorCheck {
                scope: "global".into(),
                check: "wspignore-defaults".into(),
                status: CheckStatus::Warn,
                message: format!(
                    "global wspignore missing {} default pattern(s)",
                    missing.len()
                ),
                fixable,
                details: Some(serde_json::json!({ "missing_patterns": missing_strs })),
            });
            wsp_core::progress::eprintln!(
                "  ⚠ global wspignore missing {} default pattern(s): {}",
                missing.len(),
                missing_strs.join(", ")
            );
        }
    }
}

/// W11. go.work validity — generate a missing go.work, and report one that wsp
/// will not touch because it did not generate it.
fn check_go_work_valid(
    ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    ws_scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking Go workspace");
    let go_work = lang::go::GoWork::inspect(ws_dir);
    if matches!(go_work, lang::go::GoWork::Missing) {
        // No go.work — check if Go integration would create one
        let go = lang::go::GoIntegration;
        if lang::LanguageIntegration::detect(&go, ws_dir, meta) {
            checks.push(DoctorCheck {
                scope: ws_scope.into(),
                check: "go-work-valid".into(),
                status: CheckStatus::Warn,
                message: "Go repos detected but go.work is missing".into(),
                fixable: true,
                details: None,
            });
            wsp_core::progress::eprintln!("  ⚠ Go repos detected but go.work is missing");
            if fix
                && let Ok(lang::Applied::Done) = lang::LanguageIntegration::apply(&go, ws_dir, meta)
            {
                // Re-emit as fixed
                let last = checks.last_mut().unwrap();
                last.status = CheckStatus::Ok;
                last.message = "generated go.work".into();
                wsp_core::progress::eprintln!("  ✓ generated go.work");
                *fixed += 1;
            }
        }
        return;
    }

    if let Some(reason) = go_work.left_alone() {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "go-work-valid".into(),
            status: CheckStatus::Warn,
            message: reason.clone(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ⚠ {}", reason);
    } else {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "go-work-valid".into(),
            status: CheckStatus::Ok,
            message: "go.work is valid".into(),
            fixable: false,
            details: None,
        });
        wsp_core::progress::eprintln!("  ✓ go.work is valid");
    }
}

/// W13. Mirror refspec — check clone mirrors have correct fetch refspecs.
fn check_mirror_refspec(
    clone_dir: &std::path::Path,
    dir_name: &str,
    scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking mirror fetch configuration");
    let expected_refspec = "+refs/heads/*:refs/remotes/origin/*";
    let output = match git::remote_get_url(clone_dir, "origin") {
        Ok(_) => {
            // Check fetch refspec
            match std::process::Command::new("git")
                .args(["config", "--get-all", "remote.origin.fetch"])
                .current_dir(clone_dir)
                .output()
            {
                Ok(o) => o,
                Err(_) => return,
            }
        }
        Err(_) => return,
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let refspecs: Vec<&str> = stdout.lines().collect();

    if refspecs.contains(&expected_refspec) {
        return; // Correct refspec present, no check emitted
    }

    let fixable = true;
    if fix {
        let result = std::process::Command::new("git")
            .args(["config", "--add", "remote.origin.fetch", expected_refspec])
            .current_dir(clone_dir)
            .output();
        match result {
            Ok(o) if o.status.success() => {
                checks.push(DoctorCheck {
                    scope: scope.into(),
                    check: "mirror-refspec".into(),
                    status: CheckStatus::Ok,
                    message: format!("{}: added missing fetch refspec", dir_name),
                    fixable,
                    details: None,
                });
                wsp_core::progress::eprintln!("  ✓ {}: added missing fetch refspec", dir_name);
                *fixed += 1;
            }
            _ => {
                checks.push(DoctorCheck {
                    scope: scope.into(),
                    check: "mirror-refspec".into(),
                    status: CheckStatus::Warn,
                    message: format!("{}: missing fetch refspec, fix failed", dir_name),
                    fixable,
                    details: None,
                });
                wsp_core::progress::eprintln!(
                    "  ⚠ {}: missing fetch refspec, fix failed",
                    dir_name
                );
            }
        }
    } else {
        checks.push(DoctorCheck {
            scope: scope.into(),
            check: "mirror-refspec".into(),
            status: CheckStatus::Warn,
            message: format!("{}: missing expected fetch refspec", dir_name),
            fixable,
            details: Some(serde_json::json!({
                "current_refspecs": refspecs,
                "expected": expected_refspec,
            })),
        });
        wsp_core::progress::eprintln!("  ⚠ {}: missing expected fetch refspec", dir_name);
    }
}

/// W14. Git config drift — clone's local git config differs from effective config.
fn check_git_config_drift(
    ws_dir: &std::path::Path,
    meta: &workspace::Metadata,
    effective_gc: &std::collections::BTreeMap<String, String>,
    ws_scope: &str,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking git config drift");
    if effective_gc.is_empty() {
        return;
    }

    let repo_infos = meta.repo_infos(ws_dir);
    let mut all_drifted: Vec<serde_json::Value> = Vec::new();

    for info in &repo_infos {
        let _repo = wsp_core::progress::Progress::start(format!(
            "Checking configuration for {}",
            info.identity
        ));
        if info.error.is_some() || !info.clone_dir.join(".git").exists() {
            continue;
        }

        let mut drifted_keys: Vec<serde_json::Value> = Vec::new();
        for (key, expected) in effective_gc {
            let actual = git::get_config(&info.clone_dir, key).ok();
            if actual.as_deref() != Some(expected.as_str()) {
                drifted_keys.push(serde_json::json!({
                    "key": key,
                    "expected": expected,
                    "actual": actual,
                }));
            }
        }

        if drifted_keys.is_empty() {
            continue;
        }

        all_drifted.push(serde_json::json!({
            "repo": info.identity,
            "dir": info.dir_name,
            "keys": drifted_keys,
        }));
    }

    if all_drifted.is_empty() {
        return;
    }

    let total_keys: usize = all_drifted
        .iter()
        .map(|r| r["keys"].as_array().map_or(0, |a| a.len()))
        .sum();
    let repo_count = all_drifted.len();

    if fix {
        workspace::apply_git_config(ws_dir, meta, effective_gc, None);
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "git-config-drift".into(),
            status: CheckStatus::Ok,
            message: format!(
                "applied {} git config value{} across {} repo{}",
                total_keys,
                if total_keys == 1 { "" } else { "s" },
                repo_count,
                if repo_count == 1 { "" } else { "s" },
            ),
            fixable: true,
            details: None,
        });
        wsp_core::progress::eprintln!(
            "  ✓ applied {} git config value{} across {} repo{}",
            total_keys,
            if total_keys == 1 { "" } else { "s" },
            repo_count,
            if repo_count == 1 { "" } else { "s" },
        );
        *fixed += 1;
    } else {
        checks.push(DoctorCheck {
            scope: ws_scope.into(),
            check: "git-config-drift".into(),
            status: CheckStatus::Warn,
            message: format!(
                "{} git config value{} drifted across {} repo{}",
                total_keys,
                if total_keys == 1 { "" } else { "s" },
                repo_count,
                if repo_count == 1 { "" } else { "s" },
            ),
            fixable: true,
            details: Some(serde_json::json!({ "drifted": all_drifted })),
        });
        wsp_core::progress::eprintln!(
            "  ⚠ {} git config value{} drifted across {} repo{}",
            total_keys,
            if total_keys == 1 { "" } else { "s" },
            repo_count,
            if repo_count == 1 { "" } else { "s" },
        );
    }
}

/// W15. Unapproved setup commands — repo has setup_commands that haven't been approved.
///
/// Resolves commands from all layers (registry, template, repo, workspace) and
/// checks whether the merged list is approved.
///
/// With `--fix`: invokes the interactive approval flow. In non-interactive
/// environments (no tty) the check remains fixable but the fix is skipped
/// with a hint to run `wsp repo setup` manually.
#[allow(clippy::too_many_arguments)]
fn check_unapproved_setup_commands(
    clone_dir: &std::path::Path,
    identity: &str,
    dir_name: &str,
    scope: &str,
    paths: &wsp_core::config::Paths,
    cfg: &config::Config,
    meta: &workspace::Metadata,
    fix: bool,
    checks: &mut Vec<DoctorCheck>,
    fixed: &mut usize,
) {
    let _progress = wsp_core::progress::Progress::start("Checking unapproved setup commands");
    let resolved = wsp_core::setup_commands::resolve_for_repo(
        cfg,
        None, // no template context in doctor
        Some(meta),
        identity,
        Some(clone_dir),
    )
    .dedup();
    if resolved.is_empty() {
        return; // no setup_commands from any layer
    }

    let hash = wsp_core::approvals::commands_hash(&resolved.commands);
    let store = match wsp_core::approvals::load(paths.data_dir()) {
        Ok(s) => s,
        Err(e) => {
            wsp_core::progress::eprintln!("  warning: loading approvals store: {}", e);
            return;
        }
    };

    if wsp_core::approvals::is_approved(&store, identity, &hash) {
        return; // already approved — not a problem
    }

    if fix {
        match wsp_core::setup_runner::prompt_and_run_resolved_setup(
            paths.data_dir(),
            clone_dir,
            identity,
            &resolved,
        ) {
            Ok(true) => {
                *fixed += 1;
                checks.push(DoctorCheck {
                    scope: scope.into(),
                    check: "setup-commands-approved".into(),
                    status: CheckStatus::Ok,
                    message: format!("{}: setup commands approved and run", dir_name),
                    fixable: false,
                    details: None,
                });
                wsp_core::progress::eprintln!("  ✓ {}: setup commands approved and run", dir_name);
                return;
            }
            Ok(false) => {
                // User declined or non-interactive — fall through to warn
            }
            Err(e) => {
                wsp_core::progress::eprintln!("  warning: {}: setup failed: {}", dir_name, e);
                // Fall through to warn
            }
        }
    }

    checks.push(DoctorCheck {
        scope: scope.into(),
        check: "setup-commands-approved".into(),
        status: CheckStatus::Warn,
        message: format!("{}: has unapproved setup commands", dir_name),
        fixable: true,
        details: None,
    });
    wsp_core::progress::eprintln!(
        "  ⚠ {}: has unapproved setup commands (run `wsp repo setup` or `wsp doctor --fix`)",
        dir_name
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn build_output(checks: Vec<DoctorCheck>, fixed: usize) -> DoctorOutput {
    let total = checks.len();
    let ok_count = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Ok)
        .count();
    let warn_count = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Warn)
        .count();
    let error_count = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Error)
        .count();
    let ok = warn_count == 0 && error_count == 0;

    DoctorOutput {
        ok,
        context: None,
        checks,
        summary: DoctorSummary {
            total,
            ok: ok_count,
            warn: warn_count,
            error: error_count,
            fixed,
        },
    }
}

/// Compare two git URLs for equivalence. Handles SSH vs HTTPS for the same repo.
/// Falls back to string comparison if parsing fails.
fn urls_equivalent(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    // Both parse to same identity → equivalent
    let pa = giturl::parse(a);
    let pb = giturl::parse(b);
    match (pa, pb) {
        (Ok(a), Ok(b)) => a.identity() == b.identity(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Exit code
// ---------------------------------------------------------------------------

/// Returns the appropriate exit code: 0=ok, 1=any problems found.
pub fn exit_code(output: &DoctorOutput) -> i32 {
    if output.summary.error > 0 || output.summary.warn > 0 {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    /// Create a minimal git repo at `dir` with one commit on `main`.
    fn init_git_repo(dir: &std::path::Path) {
        for args in &[
            vec!["git", "init", "--initial-branch=main"],
            vec!["git", "config", "user.email", "test@test.com"],
            vec!["git", "config", "user.name", "Test"],
            vec!["git", "config", "commit.gpgsign", "false"],
            vec!["git", "commit", "--allow-empty", "-m", "initial"],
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

    /// Create a workspace dir with .wsp.yaml metadata written to disk.
    fn create_workspace_on_disk(ws_dir: &std::path::Path, meta: &workspace::Metadata) {
        fs::create_dir_all(ws_dir).unwrap();
        workspace::save_metadata(ws_dir, meta).unwrap();
    }

    /// Build a Metadata with sensible defaults. Repos/dirs can be customized.
    fn test_metadata(
        name: &str,
        branch: &str,
        repos: std::collections::BTreeMap<String, Option<workspace::WorkspaceRepoRef>>,
    ) -> workspace::Metadata {
        workspace::Metadata {
            version: 0,
            name: name.into(),
            branch: branch.into(),
            repos,
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        }
    }

    /// Build Paths rooted under `tmp`. Does NOT create any directories — callers
    /// must `fs::create_dir_all` for whichever dirs their test needs.
    fn test_paths(tmp: &std::path::Path) -> Paths {
        Paths::from_dirs(tmp, &tmp.join("workspaces"))
    }

    // -----------------------------------------------------------------------
    // URL equivalence
    // -----------------------------------------------------------------------

    #[test]
    fn urls_equivalent_same_string() {
        assert!(urls_equivalent(
            "git@github.com:acme/repo.git",
            "git@github.com:acme/repo.git"
        ));
    }

    #[test]
    fn add_staging_is_reported_without_removal() {
        let tmp = tempfile::tempdir().unwrap();
        let staged = tmp.path().join(".wsp-add-interrupted");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("work"), "preserve me").unwrap();
        let mut checks = Vec::new();
        check_add_staging(tmp.path(), "workspace/test", &mut checks).unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "repo-add-staging");
        assert!(!checks[0].fixable);
        assert_eq!(
            checks[0].details.as_ref().unwrap()["path"],
            serde_json::json!(staged)
        );
        assert_eq!(
            fs::read_to_string(staged.join("work")).unwrap(),
            "preserve me"
        );
    }

    #[test]
    fn urls_equivalent_ssh_vs_https() {
        assert!(urls_equivalent(
            "git@github.com:acme/repo.git",
            "https://github.com/acme/repo"
        ));
    }

    #[test]
    fn urls_equivalent_different_repos() {
        assert!(!urls_equivalent(
            "git@github.com:acme/repo-a.git",
            "git@github.com:acme/repo-b.git"
        ));
    }

    #[test]
    fn head_resolves_reports_an_unborn_branch_in_a_nonempty_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(&repo_dir).unwrap();
        init_git_repo(&repo_dir);
        let out = StdCommand::new("git")
            .args(["checkout", "--orphan", "fresh"])
            .current_dir(&repo_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "checkout orphan: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let mut checks = Vec::new();
        assert!(
            !check_head_resolves(&repo_dir, "repo", "workspace/demo/repo", &mut checks),
            "an unborn branch must not be treated as healthy"
        );
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "head-resolves");
        assert_eq!(checks[0].status, CheckStatus::Error);
        assert!(!checks[0].fixable);
        assert!(checks[0].message.contains("HEAD cannot be resolved"));
    }

    #[test]
    fn head_resolves_accepts_an_empty_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("repo");
        fs::create_dir_all(&repo_dir).unwrap();
        let out = StdCommand::new("git")
            .args(["init", "--initial-branch=main"])
            .current_dir(&repo_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git init: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let mut checks = Vec::new();
        assert!(check_head_resolves(
            &repo_dir,
            "repo",
            "workspace/demo/repo",
            &mut checks
        ));
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "empty-repo");
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn build_output_counts() {
        let checks = vec![
            DoctorCheck {
                scope: "global".into(),
                check: "config-parseable".into(),
                status: CheckStatus::Ok,
                message: "ok".into(),
                fixable: false,
                details: None,
            },
            DoctorCheck {
                scope: "ws/foo".into(),
                check: "origin-url-match".into(),
                status: CheckStatus::Warn,
                message: "mismatch".into(),
                fixable: true,
                details: None,
            },
            DoctorCheck {
                scope: "ws/foo".into(),
                check: "repo-dir-exists".into(),
                status: CheckStatus::Error,
                message: "missing".into(),
                fixable: false,
                details: None,
            },
        ];
        let output = build_output(checks, 0);
        assert!(!output.ok);
        assert_eq!(output.summary.total, 3);
        assert_eq!(output.summary.ok, 1);
        assert_eq!(output.summary.warn, 1);
        assert_eq!(output.summary.error, 1);
        assert_eq!(output.summary.fixed, 0);
    }

    #[test]
    fn all_ok_output() {
        let checks = vec![DoctorCheck {
            scope: "global".into(),
            check: "config-parseable".into(),
            status: CheckStatus::Ok,
            message: "ok".into(),
            fixable: false,
            details: None,
        }];
        let output = build_output(checks, 0);
        assert!(output.ok);
    }

    #[test]
    fn exit_code_all_ok() {
        let output = build_output(
            vec![DoctorCheck {
                scope: "global".into(),
                check: "test".into(),
                status: CheckStatus::Ok,
                message: "ok".into(),
                fixable: false,
                details: None,
            }],
            0,
        );
        assert_eq!(exit_code(&output), 0);
    }

    #[test]
    fn exit_code_warnings() {
        let output = build_output(
            vec![DoctorCheck {
                scope: "global".into(),
                check: "test".into(),
                status: CheckStatus::Warn,
                message: "warn".into(),
                fixable: true,
                details: None,
            }],
            0,
        );
        assert_eq!(exit_code(&output), 1);
    }

    #[test]
    fn exit_code_errors() {
        let output = build_output(
            vec![DoctorCheck {
                scope: "global".into(),
                check: "test".into(),
                status: CheckStatus::Error,
                message: "err".into(),
                fixable: false,
                details: None,
            }],
            0,
        );
        assert_eq!(exit_code(&output), 1);
    }

    #[test]
    fn json_serialization() {
        let output = build_output(
            vec![DoctorCheck {
                scope: "global".into(),
                check: "config-parseable".into(),
                status: CheckStatus::Ok,
                message: "config is valid".into(),
                fixable: false,
                details: None,
            }],
            0,
        );
        let json = serde_json::to_string_pretty(&output).unwrap();
        assert!(json.contains("\"ok\": true"));
        assert!(json.contains("\"status\": \"ok\""));
        assert!(!json.contains("\"fixable\"")); // skip_serializing_if = false
        assert!(!json.contains("\"details\"")); // skip_serializing_if = None
    }

    #[test]
    fn json_with_details() {
        let output = build_output(
            vec![DoctorCheck {
                scope: "workspace/foo/bar".into(),
                check: "origin-url-match".into(),
                status: CheckStatus::Warn,
                message: "mismatch".into(),
                fixable: true,
                details: Some(serde_json::json!({
                    "clone_url": "git@github.com:acme/bar.git",
                    "registered_url": "https://github.com/acme/bar",
                })),
            }],
            0,
        );
        let json = serde_json::to_string_pretty(&output).unwrap();
        assert!(json.contains("\"fixable\": true"));
        assert!(json.contains("\"clone_url\""));
        assert!(json.contains("\"registered_url\""));
    }

    #[test]
    fn orphaned_mirrors_detection() {
        let tmp = tempfile::tempdir().unwrap();
        let mirrors_dir = tmp.path().join("mirrors");
        let cfg = config::Config {
            repos: std::collections::BTreeMap::from([(
                "github.com/acme/kept".to_string(),
                config::RepoEntry {
                    url: "git@github.com:acme/kept.git".into(),
                    added: chrono::Utc::now(),
                    setup_commands: None,
                    extra: Default::default(),
                },
            )]),
            ..Default::default()
        };

        // Create a mirror that's in config
        let kept_dir = mirrors_dir.join("github.com/acme/kept.git");
        fs::create_dir_all(&kept_dir).unwrap();

        // Create a mirror that's orphaned
        let orphan_dir = mirrors_dir.join("github.com/acme/orphan.git");
        fs::create_dir_all(&orphan_dir).unwrap();

        let paths = test_paths(tmp.path());

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_orphaned_mirrors(&paths, &cfg, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "orphaned-mirrors");
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].message.contains("orphan"));
    }

    fn config_with_urls(urls: &[(&str, &str)]) -> config::Config {
        config::Config {
            repos: urls
                .iter()
                .map(|(id, url)| {
                    (
                        id.to_string(),
                        config::RepoEntry {
                            url: url.to_string(),
                            added: chrono::Utc::now(),
                            setup_commands: None,
                            extra: Default::default(),
                        },
                    )
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn local_repo_paths_are_reported_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let present = tmp.path().join("present.git");
        fs::create_dir_all(&present).unwrap();
        let present = present.to_str().unwrap().replace('\\', "/");
        let gone = format!(
            "{}/gone.git",
            tmp.path().to_str().unwrap().replace('\\', "/")
        );
        let cfg = config_with_urls(&[
            ("github.com/acme/hosted", "git@github.com:acme/hosted.git"),
            ("local/aaaaaaaaaaaa/present", &present),
            ("local/bbbbbbbbbbbb/gone", &gone),
        ]);
        let mut checks = Vec::new();
        check_local_repo_paths(&cfg, &mut checks);

        assert_eq!(checks.len(), 1, "{checks:?}");
        let c = &checks[0];
        assert_eq!(c.check, "local-repo-missing");
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(
            c.message.contains("local/bbbbbbbbbbbb/gone"),
            "{}",
            c.message
        );
        assert!(c.message.contains(&gone), "{}", c.message);
        assert!(c.message.contains("wsp registry add"), "{}", c.message);
        assert!(!c.message.contains("present"), "{}", c.message);
    }

    #[test]
    fn local_repo_paths_are_silent_without_local_repos_and_ok_when_present() {
        let mut checks = Vec::new();
        let cfg = config_with_urls(&[("github.com/acme/hosted", "git@github.com:acme/hosted.git")]);
        check_local_repo_paths(&cfg, &mut checks);
        assert!(checks.is_empty(), "{checks:?}");

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_str().unwrap().replace('\\', "/");
        let cfg = config_with_urls(&[("local/aaaaaaaaaaaa/x", &dir)]);
        check_local_repo_paths(&cfg, &mut checks);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn orphaned_mirrors_none() {
        let tmp = tempfile::tempdir().unwrap();
        let mirrors_dir = tmp.path().join("mirrors");
        let cfg = config::Config {
            repos: std::collections::BTreeMap::from([(
                "github.com/acme/repo".to_string(),
                config::RepoEntry {
                    url: "git@github.com:acme/repo.git".into(),
                    added: chrono::Utc::now(),
                    setup_commands: None,
                    extra: Default::default(),
                },
            )]),
            ..Default::default()
        };

        // Only create a mirror that's in config
        let kept_dir = mirrors_dir.join("github.com/acme/repo.git");
        fs::create_dir_all(&kept_dir).unwrap();

        let paths = test_paths(tmp.path());

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_orphaned_mirrors(&paths, &cfg, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn orphaned_mirrors_fix() {
        let tmp = tempfile::tempdir().unwrap();
        let mirrors_dir = tmp.path().join("mirrors");
        let cfg = config::Config::default();

        // Create an orphaned mirror
        let orphan_dir = mirrors_dir.join("github.com/acme/orphan.git");
        fs::create_dir_all(&orphan_dir).unwrap();

        let paths = test_paths(tmp.path());

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_orphaned_mirrors(&paths, &cfg, true, &mut checks, &mut fixed);

        assert_eq!(fixed, 1);
        assert!(!orphan_dir.exists());
    }

    #[test]
    fn gc_stale_entries_none() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        let cfg = config::Config::default();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_gc_stale_entries(&paths, &cfg, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    /// Set up a workspace whose `unknown` repo is absent from the registry but
    /// whose clone has a usable `origin`. Pre-creates the mirror directory so
    /// the fix path takes the "mirror already exists" branch and never reaches
    /// the network.
    fn setup_unregistered_repo_with_origin(
        tmp: &std::path::Path,
        origin_url: &str,
    ) -> (
        std::path::PathBuf,
        workspace::Metadata,
        config::Config,
        Paths,
    ) {
        let ws_dir = tmp.join("ws");
        let meta = test_metadata(
            "test",
            "test/branch",
            std::collections::BTreeMap::from([("github.com/acme/unknown".into(), None)]),
        );
        create_workspace_on_disk(&ws_dir, &meta);

        let clone_dir = ws_dir.join(meta.dir_name("github.com/acme/unknown").unwrap());
        fs::create_dir_all(&clone_dir).unwrap();
        init_git_repo(&clone_dir);
        git::run(Some(&clone_dir), &["remote", "add", "origin", origin_url]).unwrap();

        let paths = test_paths(tmp);
        // Not `if let Ok(..)`: silently skipping this on a parse failure would
        // turn the test from "mirror already exists" into "attempt a real clone
        // over the network" — slow or flaky rather than a clear failure.
        let parsed = giturl::parse(origin_url).expect("test origin URL must parse");
        fs::create_dir_all(mirror::dir(&paths.mirrors_dir, &parsed)).unwrap();

        // Registry is empty, so the repo is unregistered.
        (ws_dir, meta, config::Config::default(), paths)
    }

    /// Returning to a host must preserve deliberate workspace-only membership.
    #[test]
    fn unregistered_repos_fix_preserves_workspace_only_membership() {
        let tmp = tempfile::tempdir().unwrap();
        let origin_url = "git@test.local:acme/unknown.git";
        let (ws_dir, meta, cfg, paths) =
            setup_unregistered_repo_with_origin(tmp.path(), origin_url);

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_unregistered_repos(
            &ws_dir,
            &meta,
            &cfg,
            &paths,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(fixed, 0);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(
            checks[0].message.contains("registration is optional"),
            "unexpected message: {}",
            checks[0].message
        );

        assert!(
            !paths.config_path.exists(),
            "doctor must not create a registry"
        );
        assert_eq!(
            git::remote_get_url(&ws_dir.join("unknown"), "origin")
                .unwrap()
                .trim(),
            origin_url
        );
    }
    #[test]
    fn unregistered_repos_fix_is_noop_without_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata(
            "test",
            "test/branch",
            std::collections::BTreeMap::from([("github.com/acme/unknown".into(), None)]),
        );
        create_workspace_on_disk(&ws_dir, &meta);
        let clone_dir = ws_dir.join(meta.dir_name("github.com/acme/unknown").unwrap());
        fs::create_dir_all(&clone_dir).unwrap();
        init_git_repo(&clone_dir); // deliberately no origin remote
        let paths = test_paths(tmp.path());

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_unregistered_repos(
            &ws_dir,
            &meta,
            &config::Config::default(),
            &paths,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(fixed, 0, "nothing was registered, so nothing was fixed");
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
        // Not `.unwrap_or(true)`: a failed load would then satisfy the
        // assertion, so a broken registry would read as an empty one.
        let saved = config::Config::load_from(&paths.config_path)
            .expect("config must remain loadable after a no-op fix");
        assert!(
            saved.repos.is_empty(),
            "registry must stay empty when there is no origin to read, got: {:?}",
            saved.repos.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn unregistered_repos_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        fs::create_dir_all(&ws_dir).unwrap();
        let paths = test_paths(tmp.path());

        let meta = workspace::Metadata {
            version: 0,
            name: "test".into(),
            branch: "test/branch".into(),
            repos: std::collections::BTreeMap::from([
                ("github.com/acme/known".into(), None),
                ("github.com/acme/unknown".into(), None),
            ]),
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        let cfg = config::Config {
            repos: std::collections::BTreeMap::from([(
                "github.com/acme/known".to_string(),
                config::RepoEntry {
                    url: "git@github.com:acme/known.git".into(),
                    added: chrono::Utc::now(),
                    setup_commands: None,
                    extra: Default::default(),
                },
            )]),
            ..Default::default()
        };

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_unregistered_repos(
            &ws_dir,
            &meta,
            &cfg,
            &paths,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "unregistered-repos");
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(!checks[0].fixable);
    }

    #[test]
    fn workspace_repo_ref_is_branch_intent_not_a_doctor_problem() {
        let meta = workspace::Metadata {
            version: 0,
            name: "test".into(),
            branch: "test/branch".into(),
            repos: std::collections::BTreeMap::from([(
                "github.com/acme/repo".into(),
                Some(workspace::WorkspaceRepoRef {
                    r#ref: "release/1.0".into(),
                    url: None,
                    extra: Default::default(),
                }),
            )]),
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };

        // A nonempty ref records the member's requested branch. Doctor must
        // leave that semantic metadata alone, including under --fix.
        assert_eq!(
            meta.repos["github.com/acme/repo"].as_ref().unwrap().r#ref,
            "release/1.0"
        );
    }

    // -----------------------------------------------------------------------
    // W4. stale-dirs-map (fix path)
    // -----------------------------------------------------------------------

    #[test]
    fn stale_dirs_map_fix() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = workspace::Metadata {
            version: 0,
            name: "test".into(),
            branch: "test/branch".into(),
            repos: std::collections::BTreeMap::from([("github.com/acme/repo".into(), None)]),
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::from([
                ("github.com/acme/repo".into(), "repo".into()),
                ("github.com/acme/removed".into(), "removed".into()),
            ]),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        create_workspace_on_disk(&ws_dir, &meta);

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_stale_dirs_map(
            &ws_dir,
            &meta,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(checks[0].message.contains("removed 1 stale dirs entries"));

        // Verify the fix persisted
        let reloaded = workspace::load_metadata(&ws_dir).unwrap();
        assert_eq!(reloaded.dirs.len(), 1);
        assert!(reloaded.dirs.contains_key("github.com/acme/repo"));
        assert!(!reloaded.dirs.contains_key("github.com/acme/removed"));
    }

    // -----------------------------------------------------------------------
    // W16. skill-files (detect + fix)
    // -----------------------------------------------------------------------

    /// A workspace as an older wsp left it: full skill text under `.claude`,
    /// nothing under `.agents`, and a skill the user added themselves.
    fn old_style_skills(ws_dir: &std::path::Path) -> String {
        for name in agentmd::skill_names() {
            let skill = agentmd::bundled_skill(name).unwrap();
            let dir = ws_dir.join(".claude/skills").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\n---\n\n{}", skill.body),
            )
            .unwrap();
        }
        let user_skill = ws_dir.join(".agents/skills/my-skill");
        fs::create_dir_all(&user_skill).unwrap();
        fs::write(user_skill.join("SKILL.md"), "mine\n").unwrap();
        fs::read_to_string(ws_dir.join(".claude/skills/wsp-manage/SKILL.md")).unwrap()
    }

    fn run_skill_check(ws_dir: &std::path::Path, fix: bool) -> (Vec<DoctorCheck>, usize) {
        let mut checks = Vec::new();
        let mut fixed = 0;
        check_skill_files(ws_dir, "workspace/test", fix, &mut checks, &mut fixed);
        (checks, fixed)
    }

    #[test]
    fn skill_files_installed_by_wsp_are_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        agentmd::update(&ws_dir, &meta).unwrap();

        let (checks, fixed) = run_skill_check(&ws_dir, false);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "skill-files");
        assert_eq!(checks[0].status, CheckStatus::Ok, "{}", checks[0].message);
        assert_eq!(fixed, 0);
    }

    #[test]
    fn skill_files_report_full_text_and_missing_files_without_touching_them() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        let full_text = old_style_skills(&ws_dir);

        let (checks, fixed) = run_skill_check(&ws_dir, false);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].fixable);
        assert_eq!(fixed, 0);
        let names = agentmd::skill_names();
        let expect = |harness: &str| -> Vec<String> {
            names
                .iter()
                .map(|n| format!("{harness}/skills/{n}/SKILL.md"))
                .collect()
        };
        assert_eq!(
            checks[0].details,
            Some(serde_json::json!({
                "missing": expect(".agents"),
                "not_stub": expect(".claude"),
                "edited": [],
            }))
        );
        assert_eq!(
            fs::read_to_string(ws_dir.join(".claude/skills/wsp-manage/SKILL.md")).unwrap(),
            full_text,
            "doctor without --fix must not rewrite skill files"
        );
        assert!(!ws_dir.join(".agents/skills/wsp-manage").exists());
    }

    #[test]
    fn skill_files_flag_an_edited_stub() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        agentmd::update(&ws_dir, &meta).unwrap();
        let path = ws_dir.join(".agents/skills/wsp-report/SKILL.md");
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("extra\n");
        fs::write(&path, text).unwrap();

        let (checks, _) = run_skill_check(&ws_dir, false);

        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(!checks[0].fixable, "an edit is not something --fix touches");
        assert_eq!(
            checks[0].details,
            Some(serde_json::json!({
                "missing": [],
                "not_stub": [],
                "edited": [".agents/skills/wsp-report/SKILL.md"],
            }))
        );
    }

    #[test]
    fn skill_files_fix_replaces_the_body_copy_skill_show_prints() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        let body = agentmd::bundled_skill("wsp-manage").unwrap().body;
        let path = ws_dir.join(".claude/skills/wsp-manage/SKILL.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &body).unwrap();

        let (checks, fixed) = run_skill_check(&ws_dir, true);

        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok, "{}", checks[0].message);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("wsp skill show wsp-manage"),
            "copy was not replaced by the stub"
        );
    }

    #[test]
    fn skill_files_fix_never_overwrites_an_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        agentmd::update(&ws_dir, &meta).unwrap();
        let path = ws_dir.join(".claude/skills/wsp-report/SKILL.md");
        let edited = format!("{}my own notes\n", fs::read_to_string(&path).unwrap());
        fs::write(&path, &edited).unwrap();
        fs::remove_dir_all(ws_dir.join(".agents/skills/wsp-manage")).unwrap();

        let (checks, fixed) = run_skill_check(&ws_dir, true);

        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            edited,
            "edit was overwritten"
        );
        assert_eq!(fixed, 1, "the missing file was repaired");
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert_eq!(
            checks[0].details,
            Some(serde_json::json!({
                "missing": [],
                "not_stub": [],
                "edited": [".claude/skills/wsp-report/SKILL.md"],
            }))
        );
    }

    #[test]
    fn skill_files_fix_rewrites_stubs_and_leaves_user_skills_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        old_style_skills(&ws_dir);
        fs::write(ws_dir.join("AGENTS.md"), "untouched\n").unwrap();

        let (checks, fixed) = run_skill_check(&ws_dir, true);

        assert_eq!(checks[0].status, CheckStatus::Ok, "{}", checks[0].message);
        assert_eq!(fixed, 1);
        assert!(agentmd::skill_file_problems(&ws_dir).is_empty());
        for harness in [".claude", ".agents"] {
            let text = fs::read_to_string(ws_dir.join(harness).join("skills/wsp-manage/SKILL.md"))
                .unwrap();
            assert!(
                text.contains("wsp skill show wsp-manage"),
                "{harness}: {text}"
            );
        }
        assert_eq!(
            fs::read_to_string(ws_dir.join(".agents/skills/my-skill/SKILL.md")).unwrap(),
            "mine\n"
        );
        assert_eq!(
            fs::read_to_string(ws_dir.join("AGENTS.md")).unwrap(),
            "untouched\n",
            "the skill fix rewrites skills only"
        );

        let (again, fixed_again) = run_skill_check(&ws_dir, false);
        assert_eq!(again[0].status, CheckStatus::Ok);
        assert_eq!(fixed_again, 0);
    }

    // -----------------------------------------------------------------------
    // W9. agents-md-valid (detect + fix)
    // -----------------------------------------------------------------------

    #[test]
    fn agents_md_valid_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);

        // Create a valid AGENTS.md with markers
        agentmd::update(&ws_dir, &meta).unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_agents_md_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "agents-md-valid");
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn agents_md_missing_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);

        // Write an AGENTS.md without markers
        fs::write(ws_dir.join("AGENTS.md"), "# My Project\nSome notes.\n").unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_agents_md_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "agents-md-valid");
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].fixable);
    }

    #[test]
    fn agents_md_missing_entirely() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_agents_md_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
    }

    #[test]
    fn agents_md_custom_import_valid() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        agentmd::update(&ws_dir, &meta).unwrap();
        let content = "# My instructions\n\n@AGENTS.md\n\nUser notes\n";
        fs::write(ws_dir.join("CLAUDE.md"), content).unwrap();
        let mut checks = Vec::new();
        let mut fixed = 0;
        check_agents_md_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert_eq!(fixed, 0);
        assert_eq!(
            fs::read_to_string(ws_dir.join("CLAUDE.md")).unwrap(),
            content
        );
    }

    #[test]
    fn agents_md_custom_claude_md_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);

        // Create valid AGENTS.md
        agentmd::update(&ws_dir, &meta).unwrap();
        // A user-owned file without an import needs manual repair
        let claude_path = ws_dir.join("CLAUDE.md");
        let _ = fs::remove_file(&claude_path);
        fs::write(&claude_path, "custom instructions").unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_agents_md_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(!checks[0].fixable);
        assert_eq!(fixed, 0);
        assert_eq!(
            fs::read_to_string(&claude_path).unwrap(),
            "custom instructions"
        );
    }

    #[test]
    fn agents_md_fix_regenerates() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);

        // Start with no AGENTS.md or CLAUDE.md
        assert!(!ws_dir.join("AGENTS.md").exists());

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_agents_md_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);

        // Verify files were created
        assert!(ws_dir.join("AGENTS.md").exists());
        let content = fs::read_to_string(ws_dir.join("AGENTS.md")).unwrap();
        assert!(content.contains(agentmd::MARKER_BEGIN));
        assert!(content.contains(agentmd::MARKER_END));

        let claude_path = ws_dir.join("CLAUDE.md");
        assert!(fs::symlink_metadata(&claude_path).unwrap().is_file());
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), "@AGENTS.md\n");
    }

    #[test]
    fn agents_md_fix_migrates_generated_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata("test", "test/branch", std::collections::BTreeMap::new());
        create_workspace_on_disk(&ws_dir, &meta);
        agentmd::update(&ws_dir, &meta).unwrap();
        let claude_path = ws_dir.join("CLAUDE.md");
        fs::remove_file(&claude_path).unwrap();
        if !wsp_core::symlink::symlink_file_or_skip("AGENTS.md", &claude_path).unwrap() {
            return;
        }
        let mut checks = Vec::new();
        let mut fixed = 0;
        check_agents_md_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );
        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(fs::symlink_metadata(&claude_path).unwrap().is_file());
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), "@AGENTS.md\n");
    }

    // -----------------------------------------------------------------------
    // W12. unregistered-repos (all registered → ok)
    // -----------------------------------------------------------------------

    #[test]
    fn unregistered_repos_all_registered() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        fs::create_dir_all(&ws_dir).unwrap();
        let paths = test_paths(tmp.path());

        let meta = test_metadata(
            "test",
            "test/branch",
            std::collections::BTreeMap::from([("github.com/acme/repo".into(), None)]),
        );
        let cfg = config::Config {
            repos: std::collections::BTreeMap::from([(
                "github.com/acme/repo".to_string(),
                config::RepoEntry {
                    url: "git@github.com:acme/repo.git".into(),
                    added: chrono::Utc::now(),
                    setup_commands: None,
                    extra: Default::default(),
                },
            )]),
            ..Default::default()
        };

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_unregistered_repos(
            &ws_dir,
            &meta,
            &cfg,
            &paths,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    // -----------------------------------------------------------------------
    // Orphaned mirrors: symlink guard
    // -----------------------------------------------------------------------

    #[test]
    #[cfg(unix)]
    fn orphaned_mirrors_symlink_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let mirrors_dir = tmp.path().join("mirrors");
        let cfg = config::Config::default();

        // Create a symlink pretending to be a mirror
        let host_dir = mirrors_dir.join("github.com/acme");
        fs::create_dir_all(&host_dir).unwrap();
        std::os::unix::fs::symlink("/tmp", host_dir.join("evil.git")).unwrap();

        let paths = test_paths(tmp.path());
        let paths = Paths {
            mirrors_dir,
            ..paths
        };

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_orphaned_mirrors(&paths, &cfg, true, &mut checks, &mut fixed);

        // Should warn but NOT fix (symlink guard)
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].message.contains("symlink"));
        assert_eq!(fixed, 0);
    }

    // -----------------------------------------------------------------------
    // G3. workspaces-dir-exists
    // -----------------------------------------------------------------------

    #[test]
    fn workspaces_dir_exists_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.workspaces_dir).unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_workspaces_dir_exists(&paths, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "workspaces-dir-exists");
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn workspaces_dir_missing_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths {
            workspaces_dir: tmp.path().join("nonexistent"),
            ..test_paths(tmp.path())
        };

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_workspaces_dir_exists(&paths, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Error);
        assert!(checks[0].fixable);
    }

    #[test]
    fn workspaces_dir_missing_fix() {
        let tmp = tempfile::tempdir().unwrap();
        let new_ws_dir = tmp.path().join("new_workspaces");
        let paths = Paths {
            workspaces_dir: new_ws_dir.clone(),
            ..test_paths(tmp.path())
        };

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_workspaces_dir_exists(&paths, true, &mut checks, &mut fixed);

        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(new_ws_dir.exists());
    }

    // -----------------------------------------------------------------------
    // G12. workspaces-hardlinkable
    // -----------------------------------------------------------------------

    /// Same filesystem, so the probe must succeed and leave nothing behind.
    #[test]
    fn hardlinks_supported_on_one_filesystem() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("data");
        let into = tmp.path().join("workspaces");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&into).unwrap();

        match git::probe_hardlinks(&from, &into).unwrap() {
            Hardlinks::Supported => {}
            Hardlinks::Unsupported(e) => panic!("probe refused within one tempdir: {}", e),
        }
        // Both probe files are gone: the link explicitly, the source on drop.
        assert_eq!(fs::read_dir(&into).unwrap().count(), 0, "link left behind");
        assert_eq!(
            fs::read_dir(&from).unwrap().count(),
            0,
            "source left behind"
        );
    }

    /// `from_dir` and `into_dir` being the same directory is a legal config
    /// (`workspaces_dir` pointed at the data dir). The probe must not read the
    /// resulting name collision as "hardlinks do not work".
    #[test]
    fn hardlinks_supported_when_both_dirs_are_the_same() {
        let tmp = tempfile::tempdir().unwrap();

        match git::probe_hardlinks(tmp.path(), tmp.path()).unwrap() {
            Hardlinks::Supported => {}
            Hardlinks::Unsupported(e) => panic!("probe refused within one dir: {}", e),
        }
        assert_eq!(
            fs::read_dir(tmp.path()).unwrap().count(),
            0,
            "probe files left behind"
        );
    }

    /// A source dir that does not exist means the probe never ran, which is
    /// distinct from having observed that hardlinks fail.
    #[test]
    fn hardlink_probe_errors_when_it_cannot_run() {
        let tmp = tempfile::tempdir().unwrap();
        let err = git::probe_hardlinks(&tmp.path().join("nonexistent"), tmp.path()).unwrap_err();
        assert!(
            err.to_string().contains("creating a probe file"),
            "unexpected error: {}",
            err
        );
    }

    /// A link target under a nonexistent directory cannot be created, which the
    /// probe must report as unsupported rather than as a failure to run. This is
    /// the only portable way to reach the `Unsupported` arm without a second
    /// filesystem; the arm the real cross-device case takes is the same one.
    #[test]
    fn hardlinks_unsupported_when_the_link_cannot_be_created() {
        let tmp = tempfile::tempdir().unwrap();
        match git::probe_hardlinks(tmp.path(), &tmp.path().join("nonexistent"))
            .expect("a link that cannot be created is an answer, not a probe failure")
        {
            Hardlinks::Unsupported(_) => {}
            Hardlinks::Supported => panic!("probe claimed a link into a missing dir succeeded"),
        }
        assert_eq!(
            fs::read_dir(tmp.path()).unwrap().count(),
            0,
            "source left behind after a failed link"
        );
    }

    #[test]
    fn workspaces_hardlinkable_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.workspaces_dir).unwrap();

        let mut checks = Vec::new();
        check_workspaces_hardlinkable(&paths, &mut checks);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "workspaces-hardlinkable");
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(!checks[0].fixable);
    }

    /// Skipped rather than warned when the workspaces dir is missing:
    /// `workspaces-dir-exists` already reports that, and a probe failure here
    /// would blame the filesystem for a missing directory.
    #[test]
    fn workspaces_hardlinkable_skipped_when_workspaces_dir_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths {
            workspaces_dir: tmp.path().join("nonexistent"),
            ..test_paths(tmp.path())
        };

        let mut checks = Vec::new();
        check_workspaces_hardlinkable(&paths, &mut checks);
        assert!(checks.is_empty(), "pushed a check: {:?}", checks);

        // ...but present-and-linkable does produce one, so the assertion above
        // is not satisfied by a function that never pushes anything.
        fs::create_dir_all(&paths.workspaces_dir).unwrap();
        check_workspaces_hardlinkable(&paths, &mut checks);
        assert_eq!(checks.len(), 1);
    }

    // -----------------------------------------------------------------------
    // G5. gc-orphaned-entries
    // -----------------------------------------------------------------------

    #[test]
    fn gc_orphaned_entries_none() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        // Empty gc dir

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_gc_orphaned_entries(&paths, false, &mut checks, &mut fixed);

        // No orphaned → no check emitted
        assert!(checks.is_empty());
    }

    #[test]
    fn gc_orphaned_entries_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());

        // Create a dir in gc/ without .wsp-gc.yaml
        let orphan = paths.gc_dir.join("orphan__12345");
        fs::create_dir_all(&orphan).unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_gc_orphaned_entries(&paths, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "gc-orphaned-entries");
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].message.contains(&orphan.display().to_string()));
        assert!(checks[0].message.contains("invalid gc metadata"));
        assert!(!checks[0].fixable);
    }

    #[test]
    fn gc_orphaned_entries_corrupt_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());

        // Create a dir with corrupt .wsp-gc.yaml
        let orphan = paths.gc_dir.join("corrupt__12345");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join(".wsp-gc.yaml"), "not: valid: gc: entry:").unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_gc_orphaned_entries(&paths, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(!checks[0].fixable);
    }

    #[test]
    fn gc_orphaned_entries_fix_repairs_missing_and_corrupt_metadata() {
        for corrupt in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let paths = test_paths(tmp.path());
            let ws_dir = paths.workspaces_dir.join("repair-me");
            fs::create_dir_all(&ws_dir).unwrap();
            let meta = test_metadata(
                "repair-me",
                "test/repair-me",
                std::collections::BTreeMap::new(),
            );
            workspace::save_metadata(&ws_dir, &meta).unwrap();
            let entry = gc::move_to_gc(&paths, &meta.name, &meta.branch).unwrap();
            let gc_path = std::path::PathBuf::from(entry.gc_path);
            let gc_meta = gc_path.join(".wsp-gc.yaml");
            if corrupt {
                fs::write(&gc_meta, "not: valid: gc: metadata:").unwrap();
            } else {
                fs::remove_file(&gc_meta).unwrap();
            }

            let mut detected = Vec::new();
            let mut detected_fixed = 0;
            check_gc_orphaned_entries(&paths, false, &mut detected, &mut detected_fixed);
            assert_eq!(detected_fixed, 0);
            assert_eq!(detected[0].status, CheckStatus::Warn);
            assert!(detected[0].fixable);
            let reported_path = detected[0].details.as_ref().unwrap()["path"]
                .as_str()
                .unwrap();
            assert_eq!(
                std::path::Path::new(reported_path).file_name(),
                gc_path.file_name()
            );

            let mut checks = Vec::new();
            let mut fixed = 0;
            check_gc_orphaned_entries(&paths, true, &mut checks, &mut fixed);

            assert_eq!(fixed, 1, "corrupt={corrupt}: repair was not counted");
            assert_eq!(checks.len(), 1);
            assert_eq!(checks[0].status, CheckStatus::Ok);
            assert!(checks[0].fixable);
            assert!(
                checks[0]
                    .message
                    .contains("repaired gc metadata for repair-me"),
                "corrupt={corrupt}: unexpected message: {}",
                checks[0].message
            );
            let listed = gc::list(&paths.gc_dir).unwrap();
            assert_eq!(listed.len(), 1, "corrupt={corrupt}: entry stayed hidden");
            assert_eq!(listed[0].name, meta.name);
            assert_eq!(listed[0].branch, meta.branch);
            assert_eq!(listed[0].original_path, ws_dir.display().to_string());
        }
    }

    #[test]
    fn gc_orphaned_entries_fix_leaves_ambiguous_data_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        let orphan = paths.gc_dir.join("valuable__not-a-timestamp");
        fs::create_dir_all(&orphan).unwrap();
        let meta = test_metadata(
            "valuable",
            "test/valuable",
            std::collections::BTreeMap::new(),
        );
        workspace::save_metadata(&orphan, &meta).unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_gc_orphaned_entries(&paths, true, &mut checks, &mut fixed);

        assert_eq!(fixed, 0);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(!checks[0].fixable);
        assert!(orphan.exists(), "ambiguous workspace data was removed");
        assert!(
            !orphan.join(".wsp-gc.yaml").exists(),
            "doctor invented metadata from an invalid timestamp"
        );
        let details = checks[0].details.as_ref().unwrap();
        assert_eq!(
            std::path::Path::new(details["path"].as_str().unwrap()).file_name(),
            orphan.file_name()
        );
        assert!(
            details["error"]
                .as_str()
                .unwrap()
                .contains("invalid removal timestamp")
        );
        assert!(
            details["guidance"]
                .as_str()
                .unwrap()
                .contains("recover them manually")
        );
    }

    // -----------------------------------------------------------------------
    // G6. gc-disk-usage
    // -----------------------------------------------------------------------

    #[test]
    fn gc_disk_usage_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.gc_dir).unwrap();

        let mut checks = Vec::new();
        check_gc_disk_usage(&paths, &mut checks);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "gc-disk-usage");
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(checks[0].message.contains("gc disk usage"));
    }

    #[test]
    fn gc_disk_usage_with_data() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());

        // Put some data in gc
        let entry_dir = paths.gc_dir.join("test__12345");
        fs::create_dir_all(&entry_dir).unwrap();
        fs::write(entry_dir.join("data.bin"), vec![0u8; 2048]).unwrap();

        let mut checks = Vec::new();
        check_gc_disk_usage(&paths, &mut checks);

        assert_eq!(checks[0].status, CheckStatus::Ok);
        // Should report bytes in details
        let bytes = checks[0].details.as_ref().unwrap()["bytes"]
            .as_u64()
            .unwrap();
        assert!(bytes >= 2048);
    }

    // -----------------------------------------------------------------------
    // G7. template-repos-parseable
    // -----------------------------------------------------------------------

    #[test]
    fn template_repos_parseable_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.templates_dir).unwrap();

        // Create a template with valid URL
        let tmpl = template::Template {
            name: Some("test".into()),
            description: None,
            wsp_version: None,
            repos: vec![template::TemplateRepo {
                url: "git@github.com:acme/repo.git".into(),
                setup_commands: None,
                extra: Default::default(),
            }],
            config: None,
            agent_md: None,
            setup_commands: None,
            extra: Default::default(),
        };
        template::save(&paths.templates_dir, "test", &tmpl).unwrap();

        let mut checks = Vec::new();
        check_template_repos_parseable(&paths, &mut checks);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "template-repos-parseable");
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn template_repos_parseable_bad_url() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.templates_dir).unwrap();

        let tmpl = template::Template {
            name: Some("bad".into()),
            description: None,
            wsp_version: None,
            repos: vec![template::TemplateRepo {
                url: "not-a-valid-url".into(),
                setup_commands: None,
                extra: Default::default(),
            }],
            config: None,
            agent_md: None,
            setup_commands: None,
            extra: Default::default(),
        };
        template::save(&paths.templates_dir, "bad", &tmpl).unwrap();

        let mut checks = Vec::new();
        check_template_repos_parseable(&paths, &mut checks);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].message.contains("failed to parse"));
    }

    // -----------------------------------------------------------------------
    // G8. template-repos-registered
    // -----------------------------------------------------------------------

    #[test]
    fn template_repos_registered_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.templates_dir).unwrap();

        let tmpl = template::Template {
            name: Some("test".into()),
            description: None,
            wsp_version: None,
            repos: vec![template::TemplateRepo {
                url: "git@github.com:acme/repo.git".into(),
                setup_commands: None,
                extra: Default::default(),
            }],
            config: None,
            agent_md: None,
            setup_commands: None,
            extra: Default::default(),
        };
        template::save(&paths.templates_dir, "test", &tmpl).unwrap();

        let cfg = config::Config {
            repos: std::collections::BTreeMap::from([(
                "github.com/acme/repo".to_string(),
                config::RepoEntry {
                    url: "git@github.com:acme/repo.git".into(),
                    added: chrono::Utc::now(),
                    setup_commands: None,
                    extra: Default::default(),
                },
            )]),
            ..Default::default()
        };

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_template_repos_registered(&paths, &cfg, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn template_repos_unregistered() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.templates_dir).unwrap();

        let tmpl = template::Template {
            name: Some("test".into()),
            description: None,
            wsp_version: None,
            repos: vec![template::TemplateRepo {
                url: "git@github.com:acme/repo.git".into(),
                setup_commands: None,
                extra: Default::default(),
            }],
            config: None,
            agent_md: None,
            setup_commands: None,
            extra: Default::default(),
        };
        template::save(&paths.templates_dir, "test", &tmpl).unwrap();

        let cfg = config::Config::default(); // No repos registered

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_template_repos_registered(&paths, &cfg, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].fixable);
        assert!(checks[0].message.contains("not in registry"));
    }

    // -----------------------------------------------------------------------
    // W5. missing-dirs-map
    // -----------------------------------------------------------------------

    #[test]
    fn missing_dirs_map_no_collision() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        // Two repos, no collision — dirs map should be empty
        let meta = workspace::Metadata {
            version: 0,
            name: "test".into(),
            branch: "test/branch".into(),
            repos: std::collections::BTreeMap::from([
                ("github.com/acme/repo1".into(), None),
                ("github.com/acme/repo2".into(), None),
            ]),
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        create_workspace_on_disk(&ws_dir, &meta);

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_missing_dirs_map(
            &ws_dir,
            &meta,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        // No collision → no check emitted
        assert!(checks.is_empty());
    }

    #[test]
    fn missing_dirs_map_collision_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        // Two repos with same short name but from different orgs → collision
        let meta = workspace::Metadata {
            version: 0,
            name: "test".into(),
            branch: "test/branch".into(),
            repos: std::collections::BTreeMap::from([
                ("github.com/org1/shared".into(), None),
                ("github.com/org2/shared".into(), None),
            ]),
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(), // Missing collision entries!
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        create_workspace_on_disk(&ws_dir, &meta);

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_missing_dirs_map(
            &ws_dir,
            &meta,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "missing-dirs-map");
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(!checks[0].fixable);
    }

    #[test]
    fn missing_dirs_map_fix_does_not_guess_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = workspace::Metadata {
            version: 0,
            name: "test".into(),
            branch: "test/branch".into(),
            repos: std::collections::BTreeMap::from([
                ("github.com/org1/shared".into(), None),
                ("github.com/org2/shared".into(), None),
            ]),
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        create_workspace_on_disk(&ws_dir, &meta);

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_missing_dirs_map(
            &ws_dir,
            &meta,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(fixed, 0);
        assert_eq!(checks[0].status, CheckStatus::Warn);

        // Ambiguous member mappings remain malformed, so the regular loader
        // deliberately rejects them. Inspect the persisted YAML directly to
        // prove doctor did not guess or write a directory assignment.
        let raw = fs::read_to_string(ws_dir.join(workspace::METADATA_FILE)).unwrap();
        let persisted: serde_yaml_ng::Value = serde_yaml_ng::from_str(&raw).unwrap();
        assert!(
            persisted["dirs"]
                .as_mapping()
                .is_none_or(serde_yaml_ng::Mapping::is_empty)
        );
    }

    #[test]
    fn missing_dirs_map_preserves_explicit_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        // Explicit names need not match a freshly computed collision layout.
        let meta = workspace::Metadata {
            version: 0,
            name: "test".into(),
            branch: "test/branch".into(),
            repos: std::collections::BTreeMap::from([
                ("github.com/org1/shared".into(), None),
                ("github.com/org2/shared".into(), None),
            ]),
            registry_urls: std::collections::BTreeMap::new(),
            created: chrono::Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: std::collections::BTreeMap::from([
                ("github.com/org1/shared".into(), "shared".into()),
                ("github.com/org2/shared".into(), "org2-shared".into()),
            ]),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        };
        create_workspace_on_disk(&ws_dir, &meta);

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_missing_dirs_map(
            &ws_dir,
            &meta,
            "workspace/test",
            true,
            &mut checks,
            &mut fixed,
        );

        assert!(checks.is_empty());
        assert_eq!(fixed, 0);
        assert_eq!(workspace::load_metadata(&ws_dir).unwrap().dirs, meta.dirs);
    }

    // -----------------------------------------------------------------------
    // W10. wspignore-defaults
    // -----------------------------------------------------------------------

    #[test]
    fn wspignore_defaults_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        // Write the default wspignore content
        fs::write(
            paths.data_dir().join("wspignore"),
            workspace::DEFAULT_WSPIGNORE,
        )
        .unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_wspignore_defaults(&paths, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "wspignore-defaults");
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn wspignore_defaults_missing_patterns() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        // Write a partial wspignore
        fs::write(paths.data_dir().join("wspignore"), "# Partial\n.DS_Store\n").unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_wspignore_defaults(&paths, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].fixable);
    }

    #[test]
    fn wspignore_defaults_fix() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        // Write a partial wspignore missing some defaults
        fs::write(paths.data_dir().join("wspignore"), "# Partial\n.DS_Store\n").unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_wspignore_defaults(&paths, true, &mut checks, &mut fixed);

        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);

        // Verify missing defaults were appended
        let content = fs::read_to_string(paths.data_dir().join("wspignore")).unwrap();
        assert!(content.contains("Thumbs.db"));
        assert!(content.contains("desktop.ini"));
    }

    // -----------------------------------------------------------------------
    // W11. go-work-valid
    // -----------------------------------------------------------------------

    #[test]
    fn go_work_valid_no_go() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata(
            "test",
            "test/branch",
            std::collections::BTreeMap::from([("github.com/acme/frontend".into(), None)]),
        );
        create_workspace_on_disk(&ws_dir, &meta);
        // Create a non-Go repo
        let repo_dir = ws_dir.join("frontend");
        fs::create_dir_all(&repo_dir).unwrap();
        fs::write(repo_dir.join("package.json"), "{}").unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_go_work_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        // No go.work, no Go repos → no check emitted
        assert!(checks.is_empty());
    }

    #[test]
    fn go_work_valid_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path().join("ws");
        let meta = test_metadata(
            "test",
            "test/branch",
            std::collections::BTreeMap::from([("github.com/acme/api".into(), None)]),
        );
        create_workspace_on_disk(&ws_dir, &meta);

        // Create Go repo and valid go.work
        let repo_dir = ws_dir.join("api");
        fs::create_dir_all(&repo_dir).unwrap();
        fs::write(
            repo_dir.join("go.mod"),
            "module example.com/api\n\ngo 1.22\n",
        )
        .unwrap();
        fs::write(
            ws_dir.join("go.work"),
            format!(
                "{}\ngo 1.22\n\nuse (\n\t./api\n)\n",
                wsp_core::lang::GO_WORK_HEADER
            ),
        )
        .unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_go_work_valid(
            &ws_dir,
            &meta,
            "workspace/test",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "go-work-valid");
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn go_work_not_generated_is_reported_and_not_fixable() {
        const HAND_WRITTEN: &str = "go 1.22\n\nuse ./api\n\nreplace x/dep => ../mine\n";
        for fix in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let ws_dir = tmp.path().join("ws");
            let meta = test_metadata(
                "test",
                "test/branch",
                std::collections::BTreeMap::from([("github.com/acme/api".into(), None)]),
            );
            create_workspace_on_disk(&ws_dir, &meta);
            let repo_dir = ws_dir.join("api");
            fs::create_dir_all(&repo_dir).unwrap();
            fs::write(
                repo_dir.join("go.mod"),
                "module example.com/api\n\ngo 1.22\n",
            )
            .unwrap();
            fs::write(ws_dir.join("go.work"), HAND_WRITTEN).unwrap();

            let mut checks = Vec::new();
            let mut fixed = 0;
            check_go_work_valid(
                &ws_dir,
                &meta,
                "workspace/test",
                fix,
                &mut checks,
                &mut fixed,
            );

            assert_eq!(checks.len(), 1);
            assert_eq!(checks[0].status, CheckStatus::Warn, "fix: {fix}");
            assert!(!checks[0].fixable, "fix: {fix}");
            assert!(
                checks[0].message.contains("move it away"),
                "{}",
                checks[0].message
            );
            assert_eq!(fixed, 0, "fix: {fix}");
            assert_eq!(
                fs::read_to_string(ws_dir.join("go.work")).unwrap(),
                HAND_WRITTEN
            );
        }
    }

    // -----------------------------------------------------------------------
    // W13. mirror-refspec
    // -----------------------------------------------------------------------

    #[test]
    fn mirror_refspec_ok() {
        let (clone_dir, _source, _ct, _st) = wsp_core::testutil::setup_clone_repo();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_mirror_refspec(
            &clone_dir,
            "repo",
            "workspace/test/repo",
            false,
            &mut checks,
            &mut fixed,
        );

        // setup_clone_repo creates proper refspecs → no check emitted
        assert!(checks.is_empty());
    }

    #[test]
    fn mirror_refspec_missing_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let clone_dir = tmp.path().join("repo");
        fs::create_dir_all(&clone_dir).unwrap();
        init_git_repo(&clone_dir);

        // Add origin remote with no fetch refspec (bare remote)
        git::run(
            Some(&clone_dir),
            &["remote", "add", "origin", "https://example.com/repo.git"],
        )
        .unwrap();
        // Remove the default fetch refspec
        let _ = std::process::Command::new("git")
            .args(["config", "--unset-all", "remote.origin.fetch"])
            .current_dir(&clone_dir)
            .output();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_mirror_refspec(
            &clone_dir,
            "repo",
            "workspace/test/repo",
            false,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check, "mirror-refspec");
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].fixable);
    }

    #[test]
    fn mirror_refspec_fix() {
        let tmp = tempfile::tempdir().unwrap();
        let clone_dir = tmp.path().join("repo");
        fs::create_dir_all(&clone_dir).unwrap();
        init_git_repo(&clone_dir);

        git::run(
            Some(&clone_dir),
            &["remote", "add", "origin", "https://example.com/repo.git"],
        )
        .unwrap();
        let _ = std::process::Command::new("git")
            .args(["config", "--unset-all", "remote.origin.fetch"])
            .current_dir(&clone_dir)
            .output();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_mirror_refspec(
            &clone_dir,
            "repo",
            "workspace/test/repo",
            true,
            &mut checks,
            &mut fixed,
        );

        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);

        // Verify refspec was added
        let output = std::process::Command::new("git")
            .args(["config", "--get-all", "remote.origin.fetch"])
            .current_dir(&clone_dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("+refs/heads/*:refs/remotes/origin/*"));
    }

    // -----------------------------------------------------------------------
    // G11: Deprecated config keys
    // -----------------------------------------------------------------------

    #[test]
    fn deprecated_config_keys_none() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        let cfg = config::Config::default();
        cfg.save_to(&paths.config_path).unwrap();

        let mut checks = Vec::new();
        let mut fixed = 0;
        check_deprecated_config_keys(&paths, &cfg, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
    }

    #[test]
    fn deprecated_config_keys_experimental_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        // Write old-format config with experimental section
        std::fs::write(
            &paths.config_path,
            "experimental:\n  enabled: true\n  shell-prompt: true\n",
        )
        .unwrap();

        let cfg = config::Config::load_from(&paths.config_path).unwrap();
        let mut checks = Vec::new();
        let mut fixed = 0;
        check_deprecated_config_keys(&paths, &cfg, false, &mut checks, &mut fixed);

        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, CheckStatus::Warn);
        assert!(checks[0].fixable);
        assert!(checks[0].message.contains("experimental"));
    }

    #[test]
    fn deprecated_config_keys_fix_migrates() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        // Write old-format config
        std::fs::write(
            &paths.config_path,
            "experimental:\n  enabled: true\n  shell-prompt: true\n  shell-tmux: window-title\n",
        )
        .unwrap();

        let cfg = config::Config::load_from(&paths.config_path).unwrap();
        let mut checks = Vec::new();
        let mut fixed = 0;
        check_deprecated_config_keys(&paths, &cfg, true, &mut checks, &mut fixed);

        assert_eq!(fixed, 1);
        assert_eq!(checks[0].status, CheckStatus::Ok);
        assert!(checks[0].message.contains("migrated"));

        // Verify the new format was written
        let reloaded = config::Config::load_from(&paths.config_path).unwrap();
        assert!(reloaded.shell_prompt_enabled());
        assert_eq!(reloaded.shell_tmux_mode(), Some("window-title"));
        // experimental section should not be written back
        let raw = std::fs::read_to_string(&paths.config_path).unwrap();
        assert!(
            !raw.contains("experimental"),
            "experimental should not appear in migrated config: {}",
            raw
        );
    }

    // -----------------------------------------------------------------------
    // Helper: format_bytes
    // -----------------------------------------------------------------------

    #[test]
    fn format_bytes_cases() {
        assert_eq!(crate::output::format_bytes(0), "0 bytes");
        assert_eq!(crate::output::format_bytes(512), "512 bytes");
        assert_eq!(crate::output::format_bytes(1024), "1.0 KB");
        assert_eq!(crate::output::format_bytes(1536), "1.5 KB");
        assert_eq!(crate::output::format_bytes(1048576), "1.0 MB");
        assert_eq!(crate::output::format_bytes(1073741824), "1.0 GB");
    }
}
