//! `wsp registry mv`: follow a repository that changed address.
//!
//! The registry entry is switched only after everything that refers to the old
//! address has been moved, and the old mirror goes last. Until then the old
//! name still resolves, so running the same command again finishes a move that
//! was interrupted at any point.

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgMatches, Command};
use clap_complete::engine::ArgValueCandidates;

use wsp_core::config::Paths;
use wsp_core::giturl::{self, Parsed};
use wsp_core::output::{Output, RegistryMoveFailure, RegistryMoveOutput};
use wsp_core::progress::Progress;
use wsp_core::{agentmd, approvals, filelock, git, mirror, template, workspace};

use super::completers;
use super::repo::strip_url_credentials;

pub fn cmd() -> Command {
    Command::new("mv")
        .visible_alias("move")
        .about("Follow a repository that moved to a new address")
        .long_about(
            "Follow a repository that moved to a new address.\n\n\
             Use this after a repository was transferred, renamed, or moved to another host or \
             directory. wsp mirrors the new address, then updates the registry, every template \
             that lists the repo, and every workspace that contains it. In each workspace, \
             the clone's origin is pointed at the new address; its directory, branches and \
             uncommitted work are not touched.\n\n\
             The destination is a URL, a local path, or owner/repo for a move within the same \
             host, which keeps the protocol of the registered URL.\n\n\
             This does not move anything on the host: transfer or rename the repository there \
             first. The move is refused when the new address shares no history with the old \
             one; --force overrides that.",
        )
        .arg(
            Arg::new("repo")
                .required(true)
                .help("Registered repo to move")
                .add(ArgValueCandidates::new(completers::complete_repos)),
        )
        .arg(
            Arg::new("destination")
                .required(true)
                .help("New URL, local path, or owner/repo on the same host"),
        )
        .arg(
            Arg::new("force")
                .short('f')
                .long("force")
                .action(ArgAction::SetTrue)
                .help("Move even if the new address is not recognizably the same repository"),
        )
}

pub fn run(matches: &ArgMatches, paths: &Paths) -> Result<Output> {
    let name = matches.get_one::<String>("repo").unwrap();
    let destination = matches.get_one::<String>("destination").unwrap();
    let force = matches.get_flag("force");

    let cfg = filelock::read_config(&paths.config_path)?;
    let identities: Vec<String> = cfg.repos.keys().cloned().collect();
    let old_id = giturl::resolve(name, &identities)?;
    let from = Parsed::from_identity(&old_id)?;

    let clone_url = match expand_shorthand(destination, &from, &cfg.repos[&old_id].url)? {
        Some(url) => url,
        None => crate::local_repo::url(destination, Some(paths))?,
    };
    let to = giturl::parse(&clone_url)?;
    let new_id = to.identity();
    // Credentials may be needed to clone, but are never persisted.
    let (url, had_creds) = strip_url_credentials(&clone_url);
    if had_creds {
        wsp_core::progress::eprintln!(
            "warning: credentials stripped from URL; use SSH or git-credential-helper instead"
        );
    }
    let shown = giturl::display_identity;
    if new_id == old_id {
        bail!("{} is already at that address", shown(&old_id));
    }
    if cfg.repos.contains_key(&new_id) {
        bail!(
            "{} is already registered; run `wsp registry rm {new_id}` first, then move {} there",
            shown(&new_id),
            shown(&old_id)
        );
    }

    let operation = Progress::start(format!("Moving {}", shown(&old_id)));
    prepare_mirror(paths, &from, &to, &clone_url, force)?;

    operation.update("Updating templates and workspaces".into());
    approvals::rename_identity(paths.data_dir(), &old_id, &new_id)?;
    let mut failed = Vec::new();
    let mut follow = |kind: &str, names: Vec<String>, step: &dyn Fn(&str) -> Result<bool>| {
        let mut moved = Vec::new();
        for name in names {
            match step(&name) {
                Ok(true) => moved.push(name),
                Ok(false) => {}
                Err(error) => failed.push(RegistryMoveFailure {
                    kind: kind.into(),
                    name,
                    error: format!("{error:#}"),
                }),
            }
        }
        moved
    };
    let templates = follow("template", template::list(&paths.templates_dir)?, &|name| {
        template::move_repo(&paths.templates_dir, name, &from, &to, &url)
    });
    let workspaces = follow(
        "workspace",
        workspace::list_all(&paths.workspaces_dir)?,
        &|name| {
            let ws_dir = workspace::dir(&paths.workspaces_dir, name);
            let Some(meta) = workspace::move_member(&ws_dir, &from, &to, &url)? else {
                return Ok(false);
            };
            // The generated guidance lists members by identity.
            if cfg.agent_md.unwrap_or(true)
                && let Err(error) = agentmd::update(&ws_dir, &meta)
            {
                wsp_core::progress::eprintln!("warning: {name}: AGENTS.md update failed: {error}");
            }
            Ok(true)
        },
    );

    filelock::with_config(&paths.config_path, |cfg| {
        if cfg.repos.contains_key(&new_id) {
            bail!("{} was registered by another process", shown(&new_id));
        }
        let mut entry = cfg
            .repos
            .remove(&old_id)
            .with_context(|| format!("{} was removed by another process", shown(&old_id)))?;
        entry.url = url.clone();
        cfg.repos.insert(new_id.clone(), entry);
        if let Some(progress) = &mut cfg.progress
            && let Some(mode) = progress.repos.remove(&old_id)
        {
            progress.repos.insert(new_id.clone(), mode);
        }
        Ok(())
    })?;

    // The move is complete without this, so a leftover is only worth a warning.
    if let Err(error) = mirror::remove(&paths.mirrors_dir, &from) {
        wsp_core::progress::eprintln!(
            "warning: the old mirror was not removed ({error}); `wsp doctor --fix` removes it"
        );
    }

    Ok(Output::RegistryMove(RegistryMoveOutput {
        from: old_id,
        to: new_id,
        url,
        workspaces,
        templates,
        failed,
    }))
}

/// Mirror the new address and check it is the repository that moved, before
/// anything refers to it. A mirror this call created is removed on refusal.
fn prepare_mirror(
    paths: &Paths,
    from: &Parsed,
    to: &Parsed,
    clone_url: &str,
    force: bool,
) -> Result<()> {
    let old_dir = mirror::dir(&paths.mirrors_dir, from);
    let new_dir = mirror::dir(&paths.mirrors_dir, to);
    let existed = new_dir.exists();
    if existed {
        // On a case-insensitive filesystem the two names can be one directory,
        // and removing the old mirror would remove the new one with it.
        if old_dir.exists() && old_dir.canonicalize()? == new_dir.canonicalize()? {
            bail!(
                "{} and {} differ only in letter case, which this filesystem does not distinguish",
                from.identity(),
                to.identity()
            );
        }
        git::remote_set_url(&new_dir, "origin", clone_url)?;
    } else {
        mirror::clone(&paths.mirrors_dir, to, clone_url).map_err(|e| {
            anyhow::anyhow!("cannot mirror {}; nothing was changed: {e}", to.identity())
        })?;
    }

    let checked = mirror::fetch(&paths.mirrors_dir, to).and_then(|()| {
        if force {
            return Ok(());
        }
        if !old_dir.exists() {
            bail!(
                "the mirror of {} is missing, so wsp cannot tell whether the new address is the \
                 same repository; pass --force to move anyway",
                giturl::display_identity(&from.identity())
            );
        }
        if !mirror::same_project(&paths.mirrors_dir, from, to)? {
            bail!(
                "{} shares no commits with {}, so it does not look like the same repository; \
                 pass --force to move anyway",
                giturl::display_identity(&to.identity()),
                giturl::display_identity(&from.identity())
            );
        }
        Ok(())
    });
    if checked.is_err() && !existed {
        let _ = mirror::remove(&paths.mirrors_dir, to);
    }
    checked
}

/// Expands `owner/repo` (or `host/owner/repo`) into a full URL modelled on the
/// registered one. `None` when `input` is a URL or a local path.
fn expand_shorthand(input: &str, from: &Parsed, registered: &str) -> Result<Option<String>> {
    if input.contains(':') || wsp_core::local_path::looks_local(input) {
        return Ok(None);
    }
    let path = input
        .strip_prefix(&format!("{}/", from.host))
        .unwrap_or(input);
    let path = path.strip_suffix(".git").unwrap_or(path);
    Parsed::from_identity(&format!("{}/{path}", from.host))
        .ok()
        // `gitlab.com/a/b` beside a github.com repo names a host, not an owner.
        .filter(|to| to.owner.matches('/').count() == 0 || !to.owner.contains('.'))
        .and_then(|to| giturl::readdress(registered, from, &to))
        .map(Some)
        .with_context(|| {
            format!(
                "cannot work out a URL from {input:?}; pass the full URL of the new address \
                 (owner/repo only works for a move within {})",
                from.host
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorthand_keeps_the_registered_protocol() {
        let https = "https://test.local/old/repo.git";
        let cases = [
            (
                "new/repo",
                https,
                Ok(Some("https://test.local/new/repo.git")),
            ),
            (
                "new/renamed.git",
                "git@test.local:old/repo.git",
                Ok(Some("git@test.local:new/renamed.git")),
            ),
            (
                "test.local/new/repo",
                https,
                Ok(Some("https://test.local/new/repo.git")),
            ),
            (
                "group/sub/repo",
                https,
                Ok(Some("https://test.local/group/sub/repo.git")),
            ),
            ("git@test.local:new/repo.git", https, Ok(None)),
            ("https://test.local/new/repo", https, Ok(None)),
            ("./repo.git", https, Ok(None)),
            ("other.local/new/repo", https, Err(())),
            ("repo", https, Err(())),
            ("../../etc", https, Ok(None)),
            ("a/../b", https, Err(())),
            ("new/repo", "/srv/git/repo.git", Err(())),
        ];
        for (input, registered, want) in cases {
            let from = giturl::parse(registered).unwrap();
            let got = expand_shorthand(input, &from, registered);
            assert_eq!(
                got.as_ref().map(Option::as_deref).map_err(|_| ()),
                want,
                "{input} against {registered}: {got:?}"
            );
        }
    }
}
