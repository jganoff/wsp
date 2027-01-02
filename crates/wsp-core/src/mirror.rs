use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::git;
use crate::giturl::Parsed;

pub fn dir(mirrors_dir: &Path, parsed: &Parsed) -> PathBuf {
    mirrors_dir.join(parsed.mirror_path())
}

pub fn clone(mirrors_dir: &Path, parsed: &Parsed, url: &str) -> Result<()> {
    let _git_policy = crate::git_policy::repository(&parsed.identity());
    let operation = crate::progress::Progress::start(format!(
        "Creating mirror for {}",
        crate::giturl::display_identity(&parsed.identity())
    ));
    if crate::giturl::is_local(url) {
        require_local_repository(url)?;
    }
    let dest = dir(mirrors_dir, parsed);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    // Publish only a complete, configured mirror. Forced process exit during
    // cancellation can leave staging files, but never a usable-looking cache.
    let staging = tempfile::Builder::new()
        .prefix(".wsp-clone-")
        .tempdir_in(dest.parent().expect("mirror directory has a parent"))?;
    let staged_mirror = staging.path().join("mirror.git");
    operation.update(format!(
        "Cloning mirror for {}",
        crate::giturl::display_identity(&parsed.identity())
    ));
    git::clone_bare(url, &staged_mirror)?;
    operation.update(format!(
        "Configuring mirror for {}",
        crate::giturl::display_identity(&parsed.identity())
    ));
    git::configure_fetch_refspec(&staged_mirror)?;
    fs::rename(&staged_mirror, &dest)?;
    Ok(())
}

/// Asks Git whether the directory holds a repository, before anything is
/// created for it: a plain directory would otherwise fail inside `git clone`
/// with Git's own wording and leave an empty mirror directory behind.
fn require_local_repository(path: &str) -> Result<()> {
    if git::run(None, &["ls-remote", "--quiet", "--", path]).is_err() {
        bail!("{path} is not a Git repository");
    }
    Ok(())
}

/// Fetch a mirror with pruning enabled.
pub fn fetch(mirrors_dir: &Path, parsed: &Parsed) -> Result<()> {
    let _git_policy = crate::git_policy::repository(&parsed.identity());
    let _operation = crate::progress::Progress::start(format!(
        "Fetching mirror for {}",
        crate::giturl::display_identity(&parsed.identity())
    ));
    let d = dir(mirrors_dir, parsed);
    git::fetch(&d, true)
}

pub fn remove(mirrors_dir: &Path, parsed: &Parsed) -> Result<()> {
    let _operation = crate::progress::Progress::start(format!(
        "Removing mirror for {}",
        crate::giturl::display_identity(&parsed.identity())
    ));
    let d = dir(mirrors_dir, parsed);
    match fs::remove_dir_all(d) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Whether two mirrors hold the same project: they share a root commit, or the
/// first one has no commits that could be lost track of.
pub fn same_project(mirrors_dir: &Path, old: &Parsed, new: &Parsed) -> Result<bool> {
    let roots = |parsed: &Parsed| {
        git::run(
            Some(&dir(mirrors_dir, parsed)),
            &["rev-list", "--max-parents=0", "--all"],
        )
    };
    let (old, new) = (roots(old)?, roots(new)?);
    Ok(old.is_empty() || old.lines().any(|root| new.lines().any(|r| r == root)))
}

pub fn exists(mirrors_dir: &Path, parsed: &Parsed) -> bool {
    dir(mirrors_dir, parsed).exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn create_test_repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path().to_str().unwrap();
        let cmds: Vec<Vec<&str>> = vec![
            vec!["git", "init", "--initial-branch=main"],
            vec!["git", "config", "user.email", "test@test.com"],
            vec!["git", "config", "user.name", "Test"],
            vec!["git", "config", "commit.gpgsign", "false"],
            vec!["git", "commit", "--allow-empty", "-m", "initial"],
        ];
        for args in cmds {
            let output = Command::new(args[0])
                .args(&args[1..])
                .current_dir(d)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "command {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        tmp
    }

    #[test]
    fn test_clone_and_exists() {
        let tmp_data = tempfile::tempdir().unwrap();
        let mirrors_dir = tmp_data.path().join("mirrors");

        let repo = create_test_repo();
        let parsed = Parsed {
            host: "test.local".into(),
            owner: "user".into(),
            repo: "test-repo".into(),
        };

        clone(&mirrors_dir, &parsed, repo.path().to_str().unwrap()).unwrap();

        assert!(exists(&mirrors_dir, &parsed));

        let d = dir(&mirrors_dir, &parsed);
        assert!(d.exists());

        let refspecs = git::run(Some(&d), &["config", "--get-all", "remote.origin.fetch"]).unwrap();
        assert!(
            refspecs.contains("+refs/heads/*:refs/heads/*"),
            "missing heads refspec"
        );
        assert!(
            refspecs.contains("+refs/heads/*:refs/remotes/origin/*"),
            "missing remotes refspec"
        );
    }

    #[test]
    fn test_fetch() {
        let tmp_data = tempfile::tempdir().unwrap();
        let mirrors_dir = tmp_data.path().join("mirrors");

        let repo = create_test_repo();
        let parsed = Parsed {
            host: "test.local".into(),
            owner: "user".into(),
            repo: "test-repo".into(),
        };

        clone(&mirrors_dir, &parsed, repo.path().to_str().unwrap()).unwrap();

        // Remove refspec to simulate a pre-fix bare clone
        let d = dir(&mirrors_dir, &parsed);
        git::run(Some(&d), &["config", "--unset-all", "remote.origin.fetch"]).unwrap();
        assert!(git::run(Some(&d), &["config", "--get", "remote.origin.fetch"]).is_err());

        // Fetch should auto-configure the missing refspec
        git::run(Some(repo.path()), &["tag", "v1.0"]).unwrap();
        fetch(&mirrors_dir, &parsed).unwrap();
        assert!(git::ref_exists(&d, "refs/tags/v1.0"));
        let original_tag = git::run(Some(&d), &["rev-parse", "refs/tags/v1.0"]).unwrap();
        git::run(
            Some(repo.path()),
            &["commit", "--allow-empty", "-m", "later"],
        )
        .unwrap();
        git::run(Some(repo.path()), &["tag", "-f", "v1.0"]).unwrap();
        fetch(&mirrors_dir, &parsed).unwrap();
        assert_eq!(
            git::run(Some(&d), &["rev-parse", "refs/tags/v1.0"]).unwrap(),
            original_tag,
            "ordinary mirror refresh must not force-move an existing tag"
        );
        git::run(Some(repo.path()), &["tag", "-d", "v1.0"]).unwrap();
        fetch(&mirrors_dir, &parsed).unwrap();
        assert!(
            git::ref_exists(&d, "refs/tags/v1.0"),
            "ordinary mirror refresh must retain tags when pruning branches"
        );

        let refspecs = git::run(Some(&d), &["config", "--get-all", "remote.origin.fetch"]).unwrap();
        assert!(
            refspecs.contains("+refs/heads/*:refs/heads/*"),
            "missing heads refspec"
        );
        assert!(
            refspecs.contains("+refs/heads/*:refs/remotes/origin/*"),
            "missing remotes refspec"
        );
    }

    #[test]
    fn test_remove() {
        let tmp_data = tempfile::tempdir().unwrap();
        let mirrors_dir = tmp_data.path().join("mirrors");

        let repo = create_test_repo();
        let parsed = Parsed {
            host: "test.local".into(),
            owner: "user".into(),
            repo: "test-repo".into(),
        };

        clone(&mirrors_dir, &parsed, repo.path().to_str().unwrap()).unwrap();
        assert!(exists(&mirrors_dir, &parsed));

        remove(&mirrors_dir, &parsed).unwrap();
        assert!(!exists(&mirrors_dir, &parsed));
    }

    #[test]
    fn test_dir() {
        let mirrors_dir = Path::new("/data/ws/mirrors");
        let parsed = Parsed {
            host: "github.com".into(),
            owner: "user".into(),
            repo: "repo-a".into(),
        };
        let d = dir(mirrors_dir, &parsed);
        assert_eq!(
            d,
            PathBuf::from("/data/ws/mirrors/github.com/user/repo-a.git")
        );
    }
}
