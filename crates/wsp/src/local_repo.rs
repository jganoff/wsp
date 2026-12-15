//! Turns a repository argument that names a place on this machine into the
//! absolute path wsp stores. Everything that accepts a repository URL from the
//! user goes through [`url`] first, so no relative path, `~` or `file:` URL is
//! ever persisted.

use anyhow::Result;
use wsp_core::config::Paths;
use wsp_core::local_path::{self, Environment};

/// Resolves `raw` when it is a local path; returns it unchanged otherwise.
///
/// `paths` names wsp's own directories, which a repository may not live in.
/// Workspace-local invocations have none.
pub fn url(raw: &str, paths: Option<&Paths>) -> Result<String> {
    if !local_path::looks_local(raw) {
        return Ok(raw.to_string());
    }
    let cwd = crate::shellcd::invocation_dir()?;
    let home = dirs::home_dir();
    let protected: Vec<_> = paths
        .into_iter()
        .flat_map(|p| {
            [
                p.mirrors_dir.clone(),
                p.workspaces_dir.clone(),
                p.gc_dir.clone(),
                p.templates_dir.clone(),
            ]
        })
        .collect();
    let env = Environment {
        cwd: &cwd,
        home: home.as_deref(),
        protected: &protected,
    };
    Ok(local_path::resolve(raw, &env)?.unwrap_or_else(|| raw.to_string()))
}

/// Splits a `repo[@branch]` argument into the repo and the requested branch.
///
/// A local path is resolved to the absolute path wsp stores. The whole argument
/// is tried first, because `@` is legal in a directory name; only when no such
/// directory exists is a trailing `@branch` taken off.
pub fn split_repo_arg(input: &str, paths: Option<&Paths>) -> Result<(String, String)> {
    if wsp_core::local_path::looks_local(input) {
        if let Ok(whole) = url(input, paths) {
            return Ok((whole, String::new()));
        }
        let name = wsp_core::giturl::parse_repo_ref(input);
        if name.len() != input.len() {
            let branch = wsp_core::giturl::parse_repo_ref_branch(input).unwrap_or("");
            return Ok((url(name, paths)?, branch.to_string()));
        }
        return Ok((url(input, paths)?, String::new()));
    }
    Ok((
        wsp_core::giturl::parse_repo_ref(input).to_string(),
        wsp_core::giturl::parse_repo_ref_branch(input)
            .unwrap_or("")
            .to_string(),
    ))
}
