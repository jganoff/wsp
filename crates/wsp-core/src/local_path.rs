//! Repositories that live on this machine's filesystem.
//!
//! A local repository is identified as `local/<h12>/<name>`: `h12` is the first
//! 12 hex digits of the SHA-256 of the repository's absolute path and `name` is
//! the sanitised directory name. The identity is a pure function of the stored
//! URL string, so [`crate::giturl::parse`] never touches the filesystem.
//!
//! Two layers keep that true:
//!
//! - **Lexical** ([`parse_absolute`], [`stored_form`]): only already-absolute
//!   paths are understood (`/srv/git/demo.git`, `C:/x/demo.git`,
//!   `C:\x\demo.git`, `//server/share/demo.git`). Windows forms are recognised
//!   on every OS so a registry written on one machine parses on another.
//! - **Entry points** ([`resolve`]): everything a user can type that needs the
//!   filesystem (relative paths, `~`, `file:` URLs, symlinks, a missing
//!   directory) is resolved once, before the URL is stored.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};

use crate::giturl::Parsed;

/// The host component of every local identity. A hosted URL may not use it.
pub(crate) const HOST: &str = "local";

const HASH_LEN: usize = 12;

/// True for input that names a place on disk rather than a hosted repo:
/// absolute, relative, `~`, Windows drive or UNC paths, and `file:` URLs.
/// scp-style `host:path` and `scheme://host/...` are never matched.
pub fn looks_local(raw: &str) -> bool {
    if raw.starts_with(['/', '\\', '~']) || raw == "." || raw == ".." {
        return true;
    }
    if raw.starts_with("./") || raw.starts_with("../") || raw.starts_with(".\\") {
        return true;
    }
    if is_drive_path(raw) {
        return true;
    }
    raw.get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
}

/// `C:\x` or `C:/x`, but not `C://host/...` (a URL whose scheme is one letter).
fn is_drive_path(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || (b[2] == b'/' && b.get(3) != Some(&b'/')))
}

/// True when `raw` is an absolute local path in one of the forms the lexical
/// layer understands.
pub(crate) fn is_absolute(raw: &str) -> bool {
    raw.starts_with('/') || raw.starts_with("\\\\") || is_drive_path(raw)
}

/// Rewrites an absolute path to the form stored in config, clone origins and
/// mirrors: forward slashes, no empty or trailing separators, `\\?\` removed.
/// A trailing `.git` is kept: it is part of the path.
pub fn stored_form(raw: &str) -> String {
    let raw = strip_verbatim(raw);
    let drive = is_drive_path(&raw);
    let windows = drive || raw.starts_with("\\\\");
    let text = if windows {
        raw.replace('\\', "/")
    } else {
        raw.clone()
    };
    let (prefix, rest) = if drive {
        text.split_at(2)
    } else {
        ("", text.as_str())
    };
    let lead = if !drive && rest.starts_with("//") && !rest.starts_with("///") {
        "//"
    } else {
        "/"
    };
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    format!("{prefix}{lead}{}", segments.join("/"))
}

/// Removes the Windows verbatim prefix that `fs::canonicalize` adds:
/// `\\?\C:\x` becomes `C:\x` and `\\?\UNC\srv\share\x` becomes `\\srv\share\x`.
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("\\\\?\\UNC\\") {
        return format!("\\\\{rest}");
    }
    if let Some(rest) = path.strip_prefix("\\\\?\\")
        && is_drive_path(rest)
    {
        return rest.to_string();
    }
    path.to_string()
}

/// The string the identity hash is computed over: the stored form with the
/// drive letter lowercased, because Windows drive letters are case-insensitive.
fn identity_path(stored: &str) -> String {
    let b = stored.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let mut s = stored.to_string();
        s[..1].make_ascii_lowercase();
        return s;
    }
    stored.to_string()
}

/// Reduces a directory name to `[A-Za-z0-9._-]`: every other character becomes
/// `_`, runs of dots shrink to one so `..` cannot appear, and leading dots go.
/// `@` and `:` would otherwise collide with `repo@branch` and `host:path`
/// parsing, and a separator would split the name into extra components.
pub(crate) fn sanitize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            c
        } else {
            '_'
        };
        if c == '.' && out.ends_with('.') {
            continue;
        }
        out.push(c);
    }
    out.trim_start_matches('.').to_string()
}

/// Parses an absolute local path into its identity. Pure: no filesystem access.
pub(crate) fn parse_absolute(raw: &str) -> Result<Parsed> {
    let stored = stored_form(raw);
    if stored.split('/').any(|s| s == "." || s == "..") {
        bail!("local path {raw:?} is not canonical (contains \".\" or \"..\")");
    }
    let basename = stored.rsplit('/').next().unwrap_or("");
    let basename = basename.strip_suffix(".git").unwrap_or(basename);
    let name = sanitize_name(basename);
    if name.is_empty() {
        bail!("local path {raw:?} has no repository name");
    }
    let digest = Sha256::digest(identity_path(&stored).as_bytes());
    let hash = format!("{digest:x}");
    Ok(Parsed {
        host: HOST.to_string(),
        owner: hash[..HASH_LEN].to_string(),
        repo: name,
    })
}

/// Where and who the user is: the inputs [`resolve`] needs from the process.
pub struct Environment<'a> {
    /// Directory relative paths are resolved against.
    pub cwd: &'a Path,
    /// Expansion of a leading `~`.
    pub home: Option<&'a Path>,
    /// Directories wsp owns. A repository inside one is refused: registering a
    /// mirror or a workspace clone as a source repository would feed wsp its
    /// own state.
    pub protected: &'a [PathBuf],
}

/// Turns what a user typed into the URL wsp stores.
///
/// Returns `Ok(None)` when `raw` is not a local path (a hosted URL or a repo
/// name) and must be handled as before. Otherwise the path is resolved against
/// the environment, symlinks are followed, and the result is the stored form of
/// an existing directory. Anything that cannot be resolved fails here, so no
/// unresolved path is ever persisted.
pub fn resolve(raw: &str, env: &Environment) -> Result<Option<String>> {
    if !looks_local(raw) {
        return Ok(None);
    }
    let path = if raw
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        match file_url_path(raw)? {
            Some(p) => p,
            // `file://otherhost/...` names a host, not a place on this machine.
            None => return Ok(None),
        }
    } else {
        expand_home(raw, env.home)?
    };
    let absolute = if path.is_absolute() {
        path
    } else {
        env.cwd.join(path)
    };
    let canonical = std::fs::canonicalize(&absolute).map_err(|e| {
        anyhow::anyhow!(
            "local repository {raw:?} cannot be used: {} ({e})",
            absolute.display()
        )
    })?;
    if !canonical.is_dir() {
        bail!(
            "local repository {raw:?} is not a directory: {}",
            canonical.display()
        );
    }
    for dir in env.protected {
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if canonical.starts_with(&dir) {
            bail!(
                "local repository {raw:?} is inside wsp's own directory {}; \
                 register the original repository instead",
                dir.display()
            );
        }
    }
    let text = canonical
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("local repository path is not valid UTF-8: {raw:?}"))?;
    let stored = stored_form(text);
    // The stored form must be one `parse` accepts, or a registration would
    // succeed here and fail on the next command.
    parse_absolute(&stored)?;
    Ok(Some(stored))
}

/// The path of a `file:` URL. `None` when the URL names a remote host.
fn file_url_path(raw: &str) -> Result<Option<PathBuf>> {
    // `Url` rewrites `file:relative/x` to `file:///relative/x`, which would
    // silently name a different directory.
    if !raw[5..].starts_with('/') {
        bail!("file: URL {raw:?} is not an absolute path on this machine");
    }
    let url =
        url::Url::parse(raw).map_err(|e| anyhow::anyhow!("invalid file: URL {raw:?}: {e}"))?;
    if url.host_str().is_some_and(|h| !h.is_empty()) {
        return Ok(None);
    }
    match url.to_file_path() {
        Ok(p) => Ok(Some(p)),
        Err(()) => bail!("file: URL {raw:?} is not an absolute path on this machine"),
    }
}

fn expand_home(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    let Some(rest) = raw.strip_prefix('~') else {
        return Ok(PathBuf::from(raw));
    };
    if !(rest.is_empty() || rest.starts_with(['/', '\\'])) {
        bail!("{raw:?}: only a bare ~ is supported, not ~user");
    }
    let Some(home) = home else {
        bail!("cannot expand ~ in {raw:?}: home directory is unknown");
    };
    Ok(home.join(rest.trim_start_matches(['/', '\\'])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_form_table() {
        let cases = [
            ("/srv/git/demo.git", "/srv/git/demo.git"),
            ("/srv/git/demo.git/", "/srv/git/demo.git"),
            ("/srv//git///demo.git//", "/srv/git/demo.git"),
            ("/", "/"),
            ("/srv/git/demo", "/srv/git/demo"),
            // `\` is an ordinary character in a POSIX path.
            ("/srv/a\\b", "/srv/a\\b"),
            ("C:/Users/me/demo.git", "C:/Users/me/demo.git"),
            ("C:\\Users\\me\\demo.git", "C:/Users/me/demo.git"),
            ("c:\\Users\\me\\demo.git\\", "c:/Users/me/demo.git"),
            ("C:\\\\Users\\\\me", "C:/Users/me"),
            ("C:/", "C:/"),
            ("\\\\?\\C:\\Users\\me\\demo.git", "C:/Users/me/demo.git"),
            ("\\\\srv\\share\\demo.git", "//srv/share/demo.git"),
            ("\\\\?\\UNC\\srv\\share\\demo.git", "//srv/share/demo.git"),
            ("//srv/share/demo.git/", "//srv/share/demo.git"),
            ("///srv/share", "/srv/share"),
        ];
        for (raw, want) in cases {
            assert_eq!(stored_form(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn sanitize_name_table() {
        let cases = [
            ("demo", "demo"),
            ("my repo", "my_repo"),
            ("a@b:c", "a_b_c"),
            ("a\\b", "a_b"),
            ("a/b", "a_b"),
            ("a..b", "a.b"),
            ("...x", "x"),
            (".hidden", "hidden"),
            ("...", ""),
            ("", ""),
            ("ünï", "_n_"),
            ("a\nb", "a_b"),
            ("a\0b", "a_b"),
            ("-x_y.z", "-x_y.z"),
        ];
        for (raw, want) in cases {
            assert_eq!(sanitize_name(raw), want, "{raw:?}");
        }
    }

    /// Every string up to length 4 over an alphabet of hostile characters comes
    /// out as something `validate_component` and the identity grammar accept.
    #[test]
    fn sanitized_names_always_pass_validation() {
        let alphabet = [
            'a', '.', '/', '\\', '@', ':', ' ', '\0', '\n', 'é', '-', '_',
        ];
        let mut inputs = vec![String::new()];
        let mut frontier = vec![String::new()];
        for _ in 0..4 {
            let mut next = Vec::new();
            for s in &frontier {
                for c in alphabet {
                    let mut t = s.clone();
                    t.push(c);
                    next.push(t);
                }
            }
            inputs.extend(next.iter().cloned());
            frontier = next;
        }
        let mut checked = 0;
        for input in &inputs {
            let name = sanitize_name(input);
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
                "{input:?} -> {name:?}"
            );
            assert!(!name.contains(".."), "{input:?} -> {name:?}");
            assert!(!name.starts_with('.'), "{input:?} -> {name:?}");
            if name.is_empty() {
                continue;
            }
            crate::giturl::validate_component(&name, "repo")
                .unwrap_or_else(|e| panic!("{input:?} -> {name:?}: {e}"));
            checked += 1;
        }
        assert!(checked > 10_000, "only {checked} names reached validation");
    }

    #[test]
    fn looks_local_table() {
        for raw in [
            "/a",
            "\\\\s\\x",
            "~",
            "~/x",
            ".",
            "..",
            "./x",
            "../x",
            ".\\x",
            "C:/x",
            "c:\\x",
            "file:///x",
            "FILE:x",
        ] {
            assert!(looks_local(raw), "{raw}");
        }
        for raw in [
            "demo",
            "a/b",
            "git@h:a/b",
            "https://h/a/b",
            "c://h/a/b",
            "c:x",
            "host:/abs",
            "",
        ] {
            assert!(!looks_local(raw), "{raw}");
        }
    }

    #[test]
    fn strip_verbatim_leaves_other_paths_alone() {
        assert_eq!(strip_verbatim("\\\\?\\C:\\x"), "C:\\x");
        assert_eq!(strip_verbatim("\\\\?\\UNC\\s\\h\\x"), "\\\\s\\h\\x");
        assert_eq!(strip_verbatim("\\\\?\\Volume{1}\\x"), "\\\\?\\Volume{1}\\x");
        assert_eq!(strip_verbatim("/srv/x"), "/srv/x");
    }

    fn env<'a>(cwd: &'a Path, home: Option<&'a Path>, protected: &'a [PathBuf]) -> Environment<'a> {
        Environment {
            cwd,
            home,
            protected,
        }
    }

    #[test]
    fn resolve_leaves_hosted_input_alone() {
        let tmp = tempfile::tempdir().unwrap();
        for raw in [
            "git@github.com:a/b.git",
            "https://github.com/a/b",
            "demo",
            "a/b",
            "file://otherhost/a/b.git",
        ] {
            assert_eq!(
                resolve(raw, &env(tmp.path(), None, &[])).unwrap(),
                None,
                "{raw}"
            );
        }
    }

    #[test]
    fn resolve_gives_one_stored_form_for_every_spelling() {
        let tmp = tempfile::tempdir().unwrap();
        // A user types an ordinary path; a verbatim `\\?\` path rejects `/`.
        let root = PathBuf::from(strip_verbatim(
            std::fs::canonicalize(tmp.path()).unwrap().to_str().unwrap(),
        ));
        let repo = root.join("srv").join("demo.git");
        std::fs::create_dir_all(&repo).unwrap();
        let want = stored_form(repo.to_str().unwrap());

        let abs = repo.to_str().unwrap().to_string();
        // A file: URL always has a rooted path: `file:///C:/x` on Windows.
        let url_path = if abs.starts_with('/') {
            abs.clone()
        } else {
            format!("/{}", abs.replace('\\', "/"))
        };
        let mut spellings = vec![
            abs.clone(),
            format!("{abs}/"),
            format!("{abs}//"),
            format!("{}/./demo.git", root.join("srv").display()),
            format!("{}/../srv/demo.git", root.join("srv").display()),
            "./demo.git".to_string(),
            format!("file://{url_path}"),
            format!("file://localhost{url_path}"),
            format!("file://{url_path}/"),
        ];
        let srv = root.join("srv");
        let environment = env(&srv, Some(&root), &[]);
        spellings.push("../srv/demo.git".into());
        spellings.push("~/srv/demo.git".into());
        for raw in &spellings {
            let got = resolve(raw, &environment)
                .unwrap_or_else(|e| panic!("{raw}: {e:#}"))
                .unwrap_or_else(|| panic!("{raw}: not local"));
            assert_eq!(got, want, "{raw}");
        }
        // And they all share an identity.
        let id = crate::giturl::parse(&want).unwrap().identity();
        assert!(id.starts_with("local/") && id.ends_with("/demo"), "{id}");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_follows_symlinks_to_one_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("real.git");
        std::fs::create_dir_all(&repo).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        let e = env(&root, None, &[]);
        let via_link = resolve(link.to_str().unwrap(), &e).unwrap().unwrap();
        let direct = resolve(repo.to_str().unwrap(), &e).unwrap().unwrap();
        assert_eq!(via_link, direct);
        assert!(direct.ends_with("/real.git"), "{direct}");
    }

    #[test]
    fn resolve_refuses_what_it_cannot_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::write(root.join("file"), "x").unwrap();
        let wsp_dir = root.join("data").join("mirrors");
        std::fs::create_dir_all(wsp_dir.join("h/o/r.git")).unwrap();
        let protected = [wsp_dir.clone()];
        let e = env(&root, None, &protected);
        let cases = [
            ("./missing.git", "cannot be used"),
            ("./file", "not a directory"),
            ("~/x", "home directory is unknown"),
            ("~other/x", "only a bare ~"),
            ("file:relative/x", "not an absolute path"),
        ];
        let mirror = wsp_dir.join("h/o/r.git");
        let mirror = mirror.to_str().unwrap();
        let wsp_dir_str = wsp_dir.to_str().unwrap();
        let cases = cases.into_iter().chain([
            (mirror, "inside wsp's own directory"),
            (wsp_dir_str, "inside wsp's own directory"),
        ]);
        for (raw, want) in cases {
            let err = resolve(raw, &e).expect_err(raw);
            assert!(format!("{err:#}").contains(want), "{raw}: {err:#}");
        }
    }

    #[test]
    fn resolve_rejects_a_directory_without_a_name() {
        let e = env(Path::new("/"), None, &[]);
        let err = resolve("/", &e).expect_err("root has no name");
        assert!(err.to_string().contains("no repository name"), "{err:#}");
    }
}
