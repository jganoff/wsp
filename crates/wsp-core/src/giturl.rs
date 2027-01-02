use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::local_path;

#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub host: String,
    pub owner: String,
    pub repo: String,
}

pub(crate) fn validate_component(s: &str, label: &str) -> Result<()> {
    if s.is_empty() {
        bail!("{} cannot be empty", label);
    }
    if s.contains("..") {
        bail!("{} contains unsafe path component \"..\": {:?}", label, s);
    }
    if s.starts_with('/') || s.ends_with('/') {
        bail!("{} contains leading/trailing slash: {:?}", label, s);
    }
    if s.contains('\0') {
        bail!("{} contains null byte: {:?}", label, s);
    }
    Ok(())
}

fn validate_parsed(p: &Parsed) -> Result<()> {
    validate_component(&p.host, "host")?;
    validate_component(&p.owner, "owner")?;
    validate_component(&p.repo, "repo")?;
    Ok(())
}

impl Parsed {
    pub fn identity(&self) -> String {
        format!("{}/{}/{}", self.host, self.owner, self.repo)
    }

    /// Parses an identity string (host/owner/repo) directly without URL round-trip.
    pub fn from_identity(identity: &str) -> Result<Self> {
        let parts: Vec<&str> = identity.splitn(2, '/').collect();
        if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
            bail!("invalid identity format: {}", identity);
        }
        let rest = parts[1];
        // Split owner from repo: last segment is repo, everything before is owner
        let parsed = match rest.rfind('/') {
            Some(i) => Parsed {
                host: parts[0].to_string(),
                owner: rest[..i].to_string(),
                repo: rest[i + 1..].to_string(),
            },
            None => bail!("invalid identity format (missing owner): {}", identity),
        };
        validate_parsed(&parsed)?;
        Ok(parsed)
    }

    pub fn mirror_path(&self) -> PathBuf {
        PathBuf::from(&self.host)
            .join(&self.owner)
            .join(format!("{}.git", self.repo))
    }
}

/// Parses a repository URL into its identity. Pure: no filesystem access.
///
/// Hosted URLs (`git@host:owner/repo`, `https://host/owner/repo`) give
/// `host/owner/repo`. An absolute local path gives `local/<hash>/<name>` (see
/// [`crate::local_path`]). Relative paths, `~` and `file:` URLs need the
/// filesystem to mean anything, so they are resolved by the command that
/// receives them ([`crate::local_path::resolve`]) and never reach this function
/// as anything but an error.
pub fn parse(raw_url: &str) -> Result<Parsed> {
    if local_path::is_absolute(raw_url) {
        return local_path::parse_absolute(raw_url);
    }
    let parsed = if raw_url.starts_with("git@") {
        parse_ssh(raw_url)
    } else {
        parse_https(raw_url)
    };
    // Only a failed parse is re-described, so no accepted URL changes meaning
    // and callers that probe with `.is_ok()` see the same answer as before.
    parsed.map_err(|e| {
        if local_path::looks_local(raw_url) {
            anyhow::anyhow!(
                "{raw_url:?} is a local path that is not absolute. wsp stores local \
                 repositories by absolute path: pass it to `wsp registry add` or \
                 `wsp repo add`, which resolve relative paths, ~ and file: URLs first"
            )
        } else {
            e
        }
    })
}

/// True when `url` is an absolute local path in the form wsp stores.
pub fn is_local(url: &str) -> bool {
    local_path::is_absolute(url)
}

/// The identity as prose for a person: a local repository's `local/<hash>/<name>`
/// reads `<name> (local)`, because the hash only keeps two paths apart. Every
/// other identity is returned unchanged. Structured output, config and
/// arguments keep the real identity.
pub fn display_identity(identity: &str) -> String {
    let mut parts = identity.splitn(3, '/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(host), Some(_), Some(name)) if host == local_path::HOST => format!("{name} (local)"),
        _ => identity.to_string(),
    }
}

/// A hosted URL must not claim the host that names local repositories, or it
/// could forge the identity of a local one.
fn reject_reserved_host(p: Parsed) -> Result<Parsed> {
    if p.host.eq_ignore_ascii_case(local_path::HOST) {
        bail!(
            "host {:?} is reserved for local repositories. For a local repo use its \
             absolute path; for a hosted one whose ssh alias is {:?}, use the real hostname",
            p.host,
            p.host
        );
    }
    Ok(p)
}

fn parse_ssh(raw: &str) -> Result<Parsed> {
    let without_prefix = raw.strip_prefix("git@").unwrap_or(raw);
    let parts: Vec<&str> = without_prefix.splitn(2, ':').collect();
    if parts.len() != 2 {
        bail!("invalid SSH URL: {}", raw);
    }

    let host = parts[0];
    let path = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 2 {
        bail!("invalid SSH URL path: {}", raw);
    }

    let parsed = Parsed {
        host: host.to_string(),
        owner: segments[..segments.len() - 1].join("/"),
        repo: segments[segments.len() - 1].to_string(),
    };
    validate_parsed(&parsed)?;
    reject_reserved_host(parsed)
}

fn parse_https(raw: &str) -> Result<Parsed> {
    let u: url::Url = raw
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid URL: {}", e))?;

    let path = u.path().trim_start_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 2 {
        bail!("invalid URL path: {}", raw);
    }

    let parsed = Parsed {
        host: u.host_str().unwrap_or("").to_string(),
        owner: segments[..segments.len() - 1].join("/"),
        repo: segments[segments.len() - 1].to_string(),
    };
    validate_parsed(&parsed)?;
    reject_reserved_host(parsed)
}

/// Rewrites `url`, which names `from`, to name `to` on the same host, keeping
/// everything else about it: protocol, user, port and `.git` suffix.
///
/// `None` when that is not possible: the host changes, either side is a local
/// path, or `url` does not spell `from`'s path literally.
pub fn readdress(url: &str, from: &Parsed, to: &Parsed) -> Option<String> {
    if is_local(url) || from.host != to.host {
        return None;
    }
    let old_path = format!("{}/{}", from.owner, from.repo);
    let at = url.rfind(&old_path)?;
    let moved = format!(
        "{}{}/{}{}",
        &url[..at],
        to.owner,
        to.repo,
        &url[at + old_path.len()..]
    );
    parse(&moved).is_ok_and(|p| p == *to).then_some(moved)
}

/// Computes the shortest unique suffix for each identity.
pub fn shortnames(identities: &[String]) -> std::collections::HashMap<String, String> {
    let mut result = std::collections::HashMap::new();

    // Pre-split all identities once to avoid repeated allocations
    let split: Vec<Vec<&str>> = identities
        .iter()
        .map(|id| id.split('/').collect())
        .collect();

    for (idx, parts) in split.iter().enumerate() {
        let mut found = false;
        // Try progressively longer suffixes starting from just the repo name
        for depth in 1..=parts.len() {
            let candidate = &parts[parts.len() - depth..];
            let unique = split.iter().enumerate().all(|(j, other)| {
                j == idx || other.len() < depth || other[other.len() - depth..] != *candidate
            });
            if unique {
                result.insert(identities[idx].clone(), candidate.join("/"));
                found = true;
                break;
            }
        }
        if !found {
            result.insert(identities[idx].clone(), identities[idx].clone());
        }
    }

    result
}

/// Resolves a shortname/partial name to a full identity.
pub fn resolve(name: &str, identities: &[String]) -> Result<String> {
    // Exact match first
    for id in identities {
        if id == name {
            return Ok(id.clone());
        }
    }

    // Suffix match
    let mut matches = Vec::new();
    for id in identities {
        let parts: Vec<&str> = id.split('/').collect();
        for i in (0..parts.len()).rev() {
            let suffix = parts[i..].join("/");
            if suffix == name {
                matches.push(id.clone());
                break;
            }
        }
    }

    match matches.len() {
        0 => bail!("repo {:?} not found", name),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => bail!(
            "repo {:?} is ambiguous, matches: {}",
            name,
            matches.join(", ")
        ),
    }
}

/// Strips any trailing `@ref` from a repo argument and returns the identity.
pub fn parse_repo_ref(arg: &str) -> &str {
    match arg.rfind('@') {
        // Ignore SSH-style git@host:... — the @ comes before the host
        Some(i) if i < arg.len() - 1 && !arg[i + 1..].contains(':') && !arg[..i].contains(':') => {
            &arg[..i]
        }
        _ => arg,
    }
}

/// Returns the branch suffix from a `repo@branch` argument, or `None` if absent.
///
/// SSH-style URLs (`git@host:user/repo`) are excluded: the `@` there precedes
/// the host (followed by a colon), not a branch name.
pub fn parse_repo_ref_branch(arg: &str) -> Option<&str> {
    match arg.rfind('@') {
        Some(i) if i < arg.len() - 1 && !arg[i + 1..].contains(':') && !arg[..i].contains(':') => {
            Some(&arg[i + 1..])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_parse() {
        let cases = vec![
            (
                "SSH github",
                "git@github.com:user/repo-a.git",
                Some(("github.com", "user", "repo-a")),
            ),
            (
                "SSH github without .git",
                "git@github.com:user/repo-a",
                Some(("github.com", "user", "repo-a")),
            ),
            (
                "HTTPS github",
                "https://github.com/user/repo-a.git",
                Some(("github.com", "user", "repo-a")),
            ),
            (
                "HTTPS github without .git",
                "https://github.com/user/repo-a",
                Some(("github.com", "user", "repo-a")),
            ),
            (
                "SSH gitlab",
                "git@gitlab.com:org/project.git",
                Some(("gitlab.com", "org", "project")),
            ),
            (
                "HTTPS bitbucket",
                "https://bitbucket.org/team/repo.git",
                Some(("bitbucket.org", "team", "repo")),
            ),
            (
                "SSH nested group",
                "git@gitlab.com:org/sub/project.git",
                Some(("gitlab.com", "org/sub", "project")),
            ),
            (
                "HTTPS nested path",
                "https://gitlab.com/org/sub/project.git",
                Some(("gitlab.com", "org/sub", "project")),
            ),
            ("invalid no path", "git@github.com:repo.git", None),
            (
                "path traversal SSH",
                "git@evil.com:../../etc/repo.git",
                None,
            ),
        ];
        for (name, url, want) in cases {
            let result = parse(url);
            match want {
                None => assert!(result.is_err(), "{}: expected error", name),
                Some((host, owner, repo)) => {
                    let got =
                        result.unwrap_or_else(|e| panic!("{}: unexpected error: {}", name, e));
                    assert_eq!(got.host, host, "{}", name);
                    assert_eq!(got.owner, owner, "{}", name);
                    assert_eq!(got.repo, repo, "{}", name);
                }
            }
        }
    }

    #[test]
    fn local_paths_that_are_not_absolute_get_one_clear_error() {
        let relative = [
            "./x",
            "../demo.git",
            "..",
            ".",
            "~/x",
            "~user/x.git",
            "\\x",
            "file:///srv/git/demo.git",
            "file://localhost/srv/git/demo.git",
            "FILE:///srv/git/demo.git",
            "file:relative/demo.git",
            ".\\x",
        ];
        for raw in relative {
            let msg = parse(raw).expect_err(raw).to_string();
            assert!(
                msg.contains("is a local path that is not absolute"),
                "{raw}: {msg}"
            );
            assert!(msg.contains("wsp registry add"), "{raw}: {msg}");
        }
    }

    /// Every hosted URL keeps the outcome it had before local paths existed,
    /// and none is mistaken for a local path.
    #[test]
    fn hosted_urls_are_unchanged() {
        let cases = [
            ("git@host:a/b.git", Some("host/a/b")),
            ("git@host:/abs/path", None),
            ("git@host:a/b/c.git", Some("host/a/b/c")),
            ("ssh://git@host/a/b.git", Some("host/a/b")),
            ("ssh://git@host:2222/a/b.git", Some("host/a/b")),
            ("https://host/a/b.git", Some("host/a/b")),
            ("http://host/a/b", Some("host/a/b")),
            ("git://host/a/b.git", Some("host/a/b")),
            ("file://otherhost/a/b.git", Some("otherhost/a/b")),
            ("c://host/a/b.git", Some("host/a/b")),
            ("host:path", None),
            ("host:a/b", None),
            ("hostname:/abs/path", None),
            ("user@host:a/b", None),
            ("github.com/a/b", None),
            ("demo.git", None),
            ("", None),
            ("c:x", None),
            ("cc:/x/y", None),
            ("https://", None),
            ("https://host/onlyone", None),
            ("https://localhost/a/b", Some("localhost/a/b")),
            ("git@local.test:me/demo.git", Some("local.test/me/demo")),
        ];
        for (raw, want) in cases {
            match (parse(raw), want) {
                (Ok(p), Some(id)) => assert_eq!(p.identity(), id, "{raw:?}"),
                (Err(e), None) => assert!(
                    !e.to_string().contains("local path"),
                    "{raw:?} wrongly called local: {e}"
                ),
                (got, want) => panic!("{raw:?}: got {got:?}, want {want:?}"),
            }
        }
    }

    #[test]
    fn the_local_host_cannot_be_claimed_by_a_hosted_url() {
        for raw in [
            "git@local:a1b2c3d4e5f6/demo.git",
            "https://local/a1b2c3d4e5f6/demo.git",
            "https://LOCAL/a1b2c3d4e5f6/demo",
            "ssh://git@local/x/y.git",
        ] {
            let msg = parse(raw).expect_err(raw).to_string();
            assert!(
                msg.contains("reserved for local repositories"),
                "{raw}: {msg}"
            );
        }
    }

    #[test]
    fn absolute_local_paths_have_a_local_identity() {
        let id = |raw: &str| {
            parse(raw)
                .unwrap_or_else(|e| panic!("{raw}: {e}"))
                .identity()
        };
        let posix = id("/srv/git/demo.git");
        assert!(posix.starts_with("local/"), "{posix}");
        assert!(posix.ends_with("/demo"), "{posix}");
        let parts: Vec<&str> = posix.split('/').collect();
        assert_eq!(parts.len(), 3, "{posix}");
        assert_eq!(parts[1].len(), 12);
        assert!(parts[1].bytes().all(|b| b.is_ascii_hexdigit()), "{posix}");

        // One directory, many spellings, one identity.
        assert_eq!(id("/srv/git/demo.git/"), posix);
        assert_eq!(id("/srv//git///demo.git"), posix);
        assert_eq!(id("/srv/git/demo.git//"), posix);
        let win = id("C:/Users/me/demo.git");
        assert_eq!(id("C:\\Users\\me\\demo.git"), win);
        assert_eq!(id("c:/Users/me/demo.git"), win);
        assert_eq!(id("C:\\Users\\me\\demo.git\\"), win);
        let unc = id("//server/share/demo.git");
        assert_eq!(id("\\\\server\\share\\demo.git"), unc);

        // Different places, different identities.
        let distinct = [
            posix.clone(),
            id("/srv/git/demo"),
            id("/srv/other/demo.git"),
            id("/srv/git/Demo.git"),
            win,
            unc,
            id("/Users/me/demo.git"),
        ];
        let set: std::collections::HashSet<_> = distinct.iter().collect();
        assert_eq!(set.len(), distinct.len(), "{distinct:?}");
    }

    #[test]
    fn display_identity_hides_only_the_local_hash() {
        let cases = [
            ("local/50f0c66bb9d6/demo", "demo (local)"),
            ("local/50f0c66bb9d6/my.repo-1", "my.repo-1 (local)"),
            ("local/50f0c66bb9d6/a b", "a b (local)"),
            ("github.com/acme/api", "github.com/acme/api"),
            (
                "gitlab.example.com/group/repo",
                "gitlab.example.com/group/repo",
            ),
            ("git.example.com/local/repo", "git.example.com/local/repo"),
            ("localhost/a/b", "localhost/a/b"),
            ("local.test/me/demo", "local.test/me/demo"),
            ("local/50f0c66bb9d6", "local/50f0c66bb9d6"),
            ("local", "local"),
            ("", ""),
            ("demo", "demo"),
        ];
        for (identity, want) in cases {
            assert_eq!(display_identity(identity), want, "{identity:?}");
        }
    }

    #[test]
    fn display_identity_matches_what_parse_gives_a_local_path() {
        let id = parse("/srv/git/demo.git").unwrap().identity();
        assert!(id.starts_with("local/"), "{id}");
        assert_eq!(display_identity(&id), "demo (local)");
    }

    /// The identity is derived from the path alone, so it is stable across
    /// releases and machines. Changing it orphans every registered local repo.
    #[test]
    fn local_identity_is_pinned() {
        assert_eq!(
            parse("/srv/git/demo.git").unwrap().identity(),
            "local/c5dd9dc62aa6/demo"
        );
    }

    #[test]
    fn local_identities_round_trip_through_the_registry_forms() {
        for raw in [
            "/srv/git/demo.git",
            "C:/x/y.git",
            "//srv/share/z",
            "/a b/c@d",
        ] {
            let p = parse(raw).unwrap();
            let again = Parsed::from_identity(&p.identity()).unwrap();
            assert_eq!(again, p, "{raw}");
            assert_eq!(p.mirror_path().components().count(), 3, "{raw}");
        }
    }

    #[test]
    fn unusable_absolute_paths_are_rejected() {
        for raw in [
            "/", "C:/", "C:\\", "/.git", "/a/./b", "/a/../b", "/...", "//",
        ] {
            assert!(parse(raw).is_err(), "{raw} should be rejected");
        }
    }

    #[test]
    fn hostile_directory_names_cannot_escape_the_identity() {
        for raw in [
            "/srv/we ird@name:x.git",
            "/srv/new\nline",
            "/srv/a..b",
            "/srv/-rf",
            "/srv/\u{202e}rtl",
        ] {
            let p = parse(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            let id = p.identity();
            assert_eq!(id.matches('/').count(), 2, "{raw} -> {id}");
            assert!(!p.repo.contains(['@', ':', '\\', '\n', ' ']), "{id}");
            assert!(!p.repo.contains(".."), "{id}");
            assert!(Parsed::from_identity(&id).is_ok(), "{id}");
        }
    }

    #[test]
    fn test_parsed_identity() {
        let p = Parsed {
            host: "github.com".into(),
            owner: "user".into(),
            repo: "repo-a".into(),
        };
        assert_eq!(p.identity(), "github.com/user/repo-a");
    }

    #[test]
    fn test_from_identity() {
        let cases = vec![
            (
                "standard",
                "github.com/user/repo-a",
                Some(("github.com", "user", "repo-a")),
            ),
            (
                "nested owner",
                "gitlab.com/org/sub/project",
                Some(("gitlab.com", "org/sub", "project")),
            ),
            ("no slash", "noslash", None),
            ("host only", "github.com/repo", None),
            ("empty", "", None),
            ("path traversal in owner", "github.com/../../etc/repo", None),
            ("path traversal in repo", "github.com/user/..", None),
        ];
        for (name, input, want) in cases {
            let result = Parsed::from_identity(input);
            match want {
                None => assert!(result.is_err(), "{}: expected error", name),
                Some((host, owner, repo)) => {
                    let got =
                        result.unwrap_or_else(|e| panic!("{}: unexpected error: {}", name, e));
                    assert_eq!(got.host, host, "{}", name);
                    assert_eq!(got.owner, owner, "{}", name);
                    assert_eq!(got.repo, repo, "{}", name);
                }
            }
        }
    }

    #[test]
    fn test_from_identity_roundtrip() {
        let identities = vec![
            "github.com/user/repo-a",
            "gitlab.com/org/sub/project",
            "bitbucket.org/team/repo",
        ];
        for id in identities {
            let parsed = Parsed::from_identity(id).unwrap();
            assert_eq!(parsed.identity(), id, "roundtrip failed for {}", id);
        }
    }

    #[test]
    fn test_parsed_mirror_path() {
        let p = Parsed {
            host: "github.com".into(),
            owner: "user".into(),
            repo: "repo-a".into(),
        };
        assert_eq!(
            p.mirror_path(),
            PathBuf::from("github.com").join("user").join("repo-a.git")
        );
    }

    #[test]
    fn test_shortnames() {
        let cases: Vec<(&str, Vec<&str>, HashMap<&str, &str>)> = vec![
            (
                "all unique repos",
                vec!["github.com/user/repo-a", "github.com/user/repo-b"],
                HashMap::from([
                    ("github.com/user/repo-a", "repo-a"),
                    ("github.com/user/repo-b", "repo-b"),
                ]),
            ),
            (
                "conflicting repo names",
                vec!["github.com/user/repo-a", "github.com/other/repo-a"],
                HashMap::from([
                    ("github.com/user/repo-a", "user/repo-a"),
                    ("github.com/other/repo-a", "other/repo-a"),
                ]),
            ),
            (
                "mixed unique and conflicting",
                vec![
                    "github.com/user/repo-a",
                    "github.com/other/repo-a",
                    "github.com/user/repo-b",
                ],
                HashMap::from([
                    ("github.com/user/repo-a", "user/repo-a"),
                    ("github.com/other/repo-a", "other/repo-a"),
                    ("github.com/user/repo-b", "repo-b"),
                ]),
            ),
            (
                "single repo",
                vec!["github.com/user/repo-a"],
                HashMap::from([("github.com/user/repo-a", "repo-a")]),
            ),
            ("empty", vec![], HashMap::new()),
        ];
        for (name, ids, want) in cases {
            let ids_owned: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
            let got = shortnames(&ids_owned);
            let want_owned: HashMap<String, String> = want
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            assert_eq!(got, want_owned, "{}", name);
        }
    }

    #[test]
    fn test_resolve() {
        let identities: Vec<String> = vec![
            "github.com/user/repo-a",
            "github.com/other/repo-a",
            "github.com/user/repo-b",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let cases = vec![
            (
                "exact match",
                "github.com/user/repo-a",
                Ok("github.com/user/repo-a"),
                "",
            ),
            (
                "unique shortname",
                "repo-b",
                Ok("github.com/user/repo-b"),
                "",
            ),
            (
                "disambiguated by owner",
                "user/repo-a",
                Ok("github.com/user/repo-a"),
                "",
            ),
            (
                "disambiguated by other owner",
                "other/repo-a",
                Ok("github.com/other/repo-a"),
                "",
            ),
            ("ambiguous shortname", "repo-a", Err(()), "ambiguous"),
            ("not found", "repo-c", Err(()), "not found"),
        ];
        for (name, input, want, err_contains) in cases {
            let result = resolve(input, &identities);
            match want {
                Ok(expected) => {
                    let got =
                        result.unwrap_or_else(|e| panic!("{}: unexpected error: {}", name, e));
                    assert_eq!(got, expected, "{}", name);
                }
                Err(()) => {
                    let err = result.unwrap_err();
                    assert!(
                        err.to_string().contains(err_contains),
                        "{}: error {:?} should contain {:?}",
                        name,
                        err,
                        err_contains
                    );
                }
            }
        }
    }

    #[test]
    fn test_parse_repo_ref() {
        let cases = vec![
            ("no ref", "api-gateway", "api-gateway"),
            ("strips branch ref", "user-service@main", "user-service"),
            ("strips tag ref", "proto@v1.0", "proto"),
            (
                "full identity strips ref",
                "github.com/acme/api@main",
                "github.com/acme/api",
            ),
            ("trailing @ kept", "repo@", "repo@"),
            (
                "ssh url preserved",
                "git@github.com:user/repo",
                "git@github.com:user/repo",
            ),
        ];
        for (name, input, want) in cases {
            let got = parse_repo_ref(input);
            assert_eq!(got, want, "{}", name);
        }
    }

    #[test]
    fn test_parse_repo_ref_branch() {
        let cases: Vec<(&str, &str, Option<&str>)> = vec![
            ("no ref", "api-gateway", None),
            ("branch ref", "user-service@main", Some("main")),
            (
                "slash branch ref",
                "repo@user/feature",
                Some("user/feature"),
            ),
            ("tag ref", "proto@v1.0", Some("v1.0")),
            (
                "full identity with ref",
                "github.com/acme/api@main",
                Some("main"),
            ),
            ("trailing @ ignored", "repo@", None),
            ("ssh url no branch", "git@github.com:user/repo", None),
            // HTTPS URLs contain ':' in the scheme, so the guard excludes them.
            // The branch is silently ignored; this is intentional and documented.
            (
                "https url branch ignored",
                "https://github.com/user/repo@main",
                None,
            ),
        ];
        for (name, input, want) in cases {
            let got = parse_repo_ref_branch(input);
            assert_eq!(got, want, "{}", name);
        }
    }
}
