use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::skill_history::HISTORICAL_SKILL_DIGESTS;
use crate::workspace::Metadata;

pub const MARKER_BEGIN: &str = "<!-- wsp:begin -->";
pub const MARKER_END: &str = "<!-- wsp:end -->";
pub const CLAUDE_IMPORT: &str = "@AGENTS.md\n";

/// Workspace-relative harness directories that hold `skills/<name>/SKILL.md`:
/// `.claude` for Claude Code and `.agents` for Codex, Gemini CLI and Cursor.
/// Every bundled skill is written to each from the same embedded source.
pub(crate) const SKILL_HARNESS_DIRS: [&str; 2] = [".claude", ".agents"];

/// Bundled skills: directory name and embedded `SKILL.md` content. The embedded
/// text is what `wsp skill show` prints; workspaces hold a stub that points at
/// it (see [`stub`]).
pub(crate) const SKILLS: [(&str, &str); 3] = [
    (
        "wsp-manage",
        include_str!("../../../skills/wsp-manage/SKILL.md"),
    ),
    (
        "wsp-report",
        include_str!("../../../skills/wsp-report/SKILL.md"),
    ),
    (
        "wsp-new-feature",
        include_str!("../../../skills/wsp-new-feature/SKILL.md"),
    ),
];

/// A bundled skill as `wsp skill show` serves it.
pub struct BundledSkill {
    pub name: &'static str,
    pub description: String,
    /// The instructions, without the frontmatter harnesses read for discovery.
    pub body: String,
}

/// Names of the bundled skills, in install order.
pub fn skill_names() -> Vec<&'static str> {
    SKILLS.iter().map(|(name, _)| *name).collect()
}

/// The bundled skill called `name`, if there is one.
pub fn bundled_skill(name: &str) -> Option<BundledSkill> {
    let (name, content) = SKILLS.iter().find(|(n, _)| *n == name)?;
    let content = unix_newlines(content);
    let (frontmatter, body) = split_frontmatter(&content);
    Some(BundledSkill {
        name,
        description: frontmatter_value(frontmatter, "description")
            .unwrap_or_default()
            .to_string(),
        body: body.trim_start_matches('\n').to_string(),
    })
}

/// A checkout with `core.autocrlf` embeds the skill files with CRLF line
/// endings; everything below reads them with LF.
fn unix_newlines(content: &str) -> String {
    content.replace("\r\n", "\n")
}

/// [`unix_newlines`] for bytes that may not be UTF-8.
fn unix_newline_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut iter = bytes.iter().peekable();
    while let Some(&b) = iter.next() {
        if b == b'\r' && iter.peek() == Some(&&b'\n') {
            continue;
        }
        out.push(b);
    }
    out
}

/// Splits `---\n...\n---\n` frontmatter from the text after it. Text without
/// frontmatter comes back whole as the body.
fn split_frontmatter(content: &str) -> (&str, &str) {
    let Some(rest) = content.strip_prefix("---\n") else {
        return ("", content);
    };
    match rest.find("\n---\n") {
        Some(end) => (&rest[..end + 1], &rest[end + "\n---\n".len()..]),
        None => ("", content),
    }
}

fn frontmatter_value<'a>(frontmatter: &'a str, key: &str) -> Option<&'a str> {
    frontmatter
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
        .map(str::trim)
}

/// What a workspace holds for a skill: the embedded frontmatter, so harnesses
/// still discover it by name and description, and a body that sends the agent
/// to the binary for the instructions. The text therefore always matches the
/// installed version, and an upgrade needs no rewrite of any workspace.
fn stub(name: &str, content: &str) -> String {
    let content = unix_newlines(content);
    let (frontmatter, _) = split_frontmatter(&content);
    format!(
        "---\n{frontmatter}---\n\n\
         This skill is served by the installed `wsp` binary, so it always matches \
         the version you are running.\n\n\
         Run `wsp skill show {name}` and follow the instructions it prints. \
         If `wsp` is not installed, tell the user instead of guessing.\n"
    )
}

/// Generate or update AGENTS.md, CLAUDE.md import, and workspace skills.
pub fn update(ws_dir: &Path, metadata: &Metadata) -> Result<()> {
    update_after_agents(ws_dir, metadata, || Ok(()))
}

/// Generate guidance and run `after_agents` once AGENTS.md has been atomically
/// replaced, before updating its auxiliary files. This narrow completion seam
/// lets callers observe the durable AGENTS.md boundary while retaining their
/// own workspace lock.
pub fn update_after_agents<F>(ws_dir: &Path, metadata: &Metadata, after_agents: F) -> Result<()>
where
    F: FnOnce() -> Result<()>,
{
    let agents_path = ws_dir.join("AGENTS.md");
    let section = build_marked_section(ws_dir, metadata);

    let content = if agents_path.exists() {
        let existing = fs::read_to_string(&agents_path).context("reading existing AGENTS.md")?;
        replace_marked_section(&existing, &section)
    } else {
        build_initial_file(metadata, &section)
    };

    // Atomic write via tempfile + rename
    let mut tmp =
        tempfile::NamedTempFile::new_in(ws_dir).context("creating temp file for AGENTS.md")?;
    tmp.write_all(content.as_bytes())
        .context("writing AGENTS.md content")?;
    tmp.persist(&agents_path)
        .context("renaming temp file to AGENTS.md")?;

    after_agents()?;
    ensure_claude_import(ws_dir)?;
    install_skill(ws_dir)?;

    Ok(())
}

fn build_marked_section(ws_dir: &Path, metadata: &Metadata) -> String {
    let mut s = String::new();

    s.push_str(MARKER_BEGIN);
    s.push('\n');
    s.push_str("## Workspace Context\n\n");
    s.push_str(
        "**Multi-repo workspace.** Do not assume the workspace root is a git repo. \
         Each directory listed below is its own independent repository with its own \
         history, build system, and dependencies. When spawning sub-agents, pass the \
         full absolute path to the specific repo directory they need.\n\n",
    );
    s.push_str("| Property | Value |\n");
    s.push_str("|----------|-------|\n");
    s.push_str(&format!("| Workspace | {} |\n", metadata.name));
    s.push_str(&format!("| Branch | {} |\n", metadata.branch));
    s.push('\n');

    s.push_str("## Repositories\n\n");
    s.push_str("| Repo | Directory |\n");
    s.push_str("|------|-----------|\n");

    for identity in metadata.repos.keys() {
        let dir = metadata
            .dir_name(identity)
            .unwrap_or_else(|_| identity.clone());
        s.push_str(&format!("| {} | {} |\n", identity, dir));
    }

    s.push_str("\n## Workspace Boundary\n\n");
    s.push_str(
        "**The workspace root is managed by wsp. Do not create, modify, or delete any files \
         here.** Only edit files inside the repo directories listed above.\n\
         Do not touch other copies of these repos elsewhere on disk. Authorized `wsp` commands \
         may update workspace metadata and generated guidance at this root.\n",
    );

    s.push_str("\n## Per-Repo Conventions\n\n");
    s.push_str(
        "Each repo may have its own `CLAUDE.md` or `AGENTS.md` with build commands, \
         architecture notes, and file conventions. Always check those before creating \
         new files or making assumptions about project structure.\n",
    );

    s.push_str("\n## Quick Reference\n\n");
    s.push_str("```bash\n");
    s.push_str("wsp st                  # status across all repos\n");
    s.push_str("wsp diff                # diff across all repos\n");
    s.push_str("wsp repo add <repo>     # add repo to workspace\n");
    s.push_str("wsp repo rm <repo>      # remove repo from workspace\n");
    s.push_str("wsp exec <name> -- cmd  # run command in each repo\n");
    s.push_str("```\n");

    s.push_str("\n## Isolated Workspace Use\n\n");
    s.push_str(
        "When this workspace is mounted without global wsp state, use `wsp st --json`, \
         `wsp repo ls --json`, `wsp diff --json`, `wsp log --json`, `wsp describe`, \
         `wsp repo add <url>`, `wsp repo rm`, `wsp repo fetch`, `wsp sync`, and \
         `wsp exec` from this workspace. Adding a URL changes this workspace only; it \
         does not register the repository globally. Fetch and sync use the clone's `origin` \
         when a shared mirror is unavailable. When global access returns, those workspace \
         members remain usable and are not registered or rewritten automatically.\n",
    );
    s.push_str("\n## New Features\n\n");
    s.push_str(
        "To start a new feature, use the **/wsp-new-feature** skill to create a wsp workspace.\n",
    );

    s.push_str("\n## Troubleshooting\n\n");
    s.push_str(
        "If you encounter a wsp issue, use the **/wsp-report** skill to gather diagnostics and file a GitHub issue.\n\n",
    );
    s.push_str(
        "Or report manually at <https://github.com/jganoff/wsp/issues> with the output of `wsp --version`, `uname -srm`, and `wsp st --json`.\n",
    );
    s.push_str("\n## Feedback Loop\n\n");
    s.push_str(
        "When you encounter friction with any tool in this workspace (wsp, build scripts, \
         CI, tasks), suggest filing an issue on the relevant repo. Don't silently work \
         around problems — surface them.\n",
    );

    if ws_dir.join("go.work").exists() {
        s.push_str("\n## Go Module Build Notes\n\n");
        s.push_str(
            "This workspace has a `go.work` file at its root. The `go` toolchain searches \
             upward for `go.work`, so any `go` command run inside a member repo inherits \
             the workspace module graph. This can break per-repo linters and test coverage \
             tools.\n\n\
             **Always prefix per-repo Go commands with `GOWORK=off`:**\n\n\
             ```sh\n\
             GOWORK=off task default    # fmt, tidy, lint, test\n\
             GOWORK=off task lint\n\
             GOWORK=off task test\n\
             GOWORK=off go test ./...\n\
             ```\n",
        );
    }

    s.push_str(MARKER_END);
    s.push('\n');

    s
}

/// Extract user-written content from AGENTS.md (everything outside the wsp markers).
/// Returns None if there's no meaningful user content.
pub fn extract_user_content(agents_md: &str) -> Option<String> {
    let begin = agents_md.find(MARKER_BEGIN);
    let end = agents_md.find(MARKER_END);

    let user_part = match (begin, end) {
        (Some(b), Some(e)) if b < e => {
            let before = agents_md[..b].trim();
            let after_end = e + MARKER_END.len();
            let after = agents_md[after_end..].trim();
            let mut parts = Vec::new();
            if !before.is_empty() {
                parts.push(before);
            }
            if !after.is_empty() {
                parts.push(after);
            }
            if parts.is_empty() {
                return None;
            }
            parts.join("\n\n")
        }
        _ => {
            // No markers — the whole file is user content
            let trimmed = agents_md.trim();
            if trimmed.is_empty() {
                return None;
            }
            trimmed.to_string()
        }
    };

    // Filter out the default placeholder comment
    let filtered = user_part
        .replace(
            "<!-- Add your project-specific notes for AI agents here -->",
            "",
        )
        .trim()
        .to_string();

    if filtered.is_empty() {
        None
    } else {
        Some(filtered)
    }
}

fn build_initial_file(metadata: &Metadata, section: &str) -> String {
    let mut s = String::new();
    s.push_str(&format!("# Workspace: {}\n\n", metadata.name));
    s.push_str("<!-- Add your project-specific notes for AI agents here -->\n\n");
    s.push_str(section);
    s
}

fn replace_marked_section(existing: &str, new_section: &str) -> String {
    let begin_idx = existing.find(MARKER_BEGIN);
    let end_idx = existing.find(MARKER_END);

    match (begin_idx, end_idx) {
        (Some(b), Some(e)) if b < e => {
            let end_of_marker = e + MARKER_END.len();
            let mut result = String::new();
            result.push_str(&existing[..b]);
            result.push_str(new_section);
            // Skip any trailing newline after the end marker
            let rest_start = if existing[end_of_marker..].starts_with('\n') {
                end_of_marker + 1
            } else {
                end_of_marker
            };
            if rest_start < existing.len() {
                result.push_str(&existing[rest_start..]);
            }
            result
        }
        _ => {
            // Missing, malformed, or inverted markers — append
            let mut result = existing.to_string();
            if !result.is_empty() {
                if !result.ends_with('\n') {
                    result.push('\n');
                }
                result.push('\n');
            }
            result.push_str(new_section);
            result
        }
    }
}

fn ensure_claude_import(ws_dir: &Path) -> Result<()> {
    let path = ws_dir.join("CLAUDE.md");
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if fs::read_link(&path).context("reading CLAUDE.md symlink")? != Path::new("AGENTS.md")
            {
                return Ok(());
            }
        }
        Ok(_) => return Ok(()), // Existing files are user-owned.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("checking CLAUDE.md"),
    }

    // Persist replaces the directory entry without writing through a symlink.
    let mut tmp =
        tempfile::NamedTempFile::new_in(ws_dir).context("creating temp file for CLAUDE.md")?;
    tmp.write_all(CLAUDE_IMPORT.as_bytes())
        .context("writing CLAUDE.md import")?;
    tmp.persist(&path)
        .context("replacing CLAUDE.md with import")?;
    Ok(())
}

/// Why a bundled skill file in a workspace is not the stub wsp installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillFileProblem {
    /// The file does not exist.
    Missing,
    /// The file is byte-for-byte a copy wsp wrote before skills became stubs.
    /// Nothing in it was edited, so `doctor --fix` may replace it.
    Copy,
    /// The file holds something else: an edit, or a file from another source.
    /// It is never overwritten.
    Edited,
}

/// Whether `bytes` is exactly a copy of the bundled skill `name` that wsp wrote
/// in some release: the current instructions `wsp skill show` prints, the same
/// with frontmatter, the current full embedded `SKILL.md`, or any past version
/// listed in `skill_history.rs`. Line endings are compared as `\n`, so a copy
/// checked out or written with CRLF endings still counts as unmodified.
fn is_unmodified_copy(name: &str, bytes: &[u8]) -> bool {
    let Some(skill) = bundled_skill(name) else {
        return false;
    };
    let normalized = unix_newline_bytes(bytes);
    let bytes = normalized.as_slice();
    let embedded = SKILLS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, content)| unix_newlines(content))
        .unwrap_or_default();
    let current = [
        skill.body.clone(),
        format!("---\nname: {name}\n---\n\n{}", skill.body),
        embedded,
    ]
    .iter()
    .any(|candidate| candidate.as_bytes() == bytes);
    if current {
        return true;
    }
    let digest = format!("{:x}", Sha256::digest(bytes));
    HISTORICAL_SKILL_DIGESTS
        .iter()
        .any(|(n, d)| *n == name && *d == digest)
}

/// Every bundled skill file under every harness directory that differs from
/// the stub [`install_skill`] writes, as a workspace-relative path with `/`
/// separators and the reason. Empty when every file is the current stub.
pub fn skill_file_problems(ws_dir: &Path) -> Vec<(String, SkillFileProblem)> {
    let mut problems = Vec::new();
    for harness in SKILL_HARNESS_DIRS {
        for (name, content) in SKILLS {
            let rel = format!("{harness}/skills/{name}/SKILL.md");
            let path = ws_dir
                .join(harness)
                .join("skills")
                .join(name)
                .join("SKILL.md");
            match fs::read(&path) {
                Ok(bytes) if bytes == stub(name, content).as_bytes() => {}
                Ok(bytes) if is_unmodified_copy(name, &bytes) => {
                    problems.push((rel, SkillFileProblem::Copy))
                }
                Ok(_) => problems.push((rel, SkillFileProblem::Edited)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    problems.push((rel, SkillFileProblem::Missing))
                }
                Err(_) => problems.push((rel, SkillFileProblem::Edited)),
            }
        }
    }
    problems
}

/// Write the stub over every skill file that is missing or an unmodified copy.
/// Edited files are left as they are. Returns the paths written.
pub fn repair_skill_files(ws_dir: &Path) -> Result<Vec<String>> {
    let mut written = Vec::new();
    for (rel, problem) in skill_file_problems(ws_dir) {
        if problem == SkillFileProblem::Edited {
            continue;
        }
        let name = rel
            .split('/')
            .nth(2)
            .expect("skill paths are <harness>/skills/<name>/SKILL.md");
        let (_, content) = SKILLS
            .iter()
            .find(|(n, _)| *n == name)
            .expect("skill paths name a bundled skill");
        let path = ws_dir.join(&rel);
        fs::create_dir_all(path.parent().expect("skill path has a directory"))
            .with_context(|| format!("creating {rel}'s directory"))?;
        fs::write(&path, stub(name, content)).with_context(|| format!("writing {rel}"))?;
        written.push(rel);
    }
    Ok(written)
}

/// Write the stub for every bundled skill into every harness directory,
/// replacing whatever is there. Other skills in those directories are left
/// alone.
fn install_skill(ws_dir: &Path) -> Result<()> {
    for harness in SKILL_HARNESS_DIRS {
        for (name, content) in SKILLS {
            let dir = ws_dir.join(harness).join("skills").join(name);
            fs::create_dir_all(&dir)
                .with_context(|| format!("creating {harness}/skills/{name} directory"))?;
            fs::write(dir.join("SKILL.md"), stub(name, content))
                .with_context(|| format!("writing {harness}/skills/{name}/SKILL.md"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use chrono::Utc;

    use crate::symlink::symlink_file;
    use crate::workspace::{Metadata, WorkspaceRepoRef};

    fn symlinks_available(dir: &Path) -> bool {
        let probe = dir.join(".symlink_probe");
        let ok = symlink_file(".", &probe).is_ok() && fs::symlink_metadata(&probe).is_ok();
        let _ = fs::remove_file(&probe);
        ok
    }

    fn make_metadata(name: &str, branch: &str, repos: &[(&str, Option<&str>)]) -> Metadata {
        let mut map = BTreeMap::new();
        for (id, r) in repos {
            match r {
                Some(ref_str) => {
                    map.insert(
                        id.to_string(),
                        Some(WorkspaceRepoRef {
                            r#ref: ref_str.to_string(),
                            url: None,
                            extra: Default::default(),
                        }),
                    );
                }
                None => {
                    map.insert(id.to_string(), None);
                }
            }
        }
        Metadata {
            version: 0,
            name: name.into(),
            branch: branch.into(),
            repos: map,
            registry_urls: std::collections::BTreeMap::new(),
            created: Utc::now(),
            description: None,
            last_used: None,
            created_from: None,
            dirs: BTreeMap::new(),
            config: None,
            setup_commands: std::collections::BTreeMap::new(),
            extra: Default::default(),
        }
    }

    fn make_metadata_with_dirs(
        name: &str,
        branch: &str,
        repos: &[(&str, Option<&str>)],
        dirs: &[(&str, &str)],
    ) -> Metadata {
        let mut meta = make_metadata(name, branch, repos);
        for (k, v) in dirs {
            meta.dirs.insert(k.to_string(), v.to_string());
        }
        meta
    }

    // --- Marker parsing tests (pure string, no FS) ---

    #[test]
    fn test_replace_marked_section() {
        struct Case {
            name: &'static str,
            existing: &'static str,
            new_section: &'static str,
            want_contains: Vec<&'static str>,
            want_not_contains: Vec<&'static str>,
        }

        let cases = vec![
            Case {
                name: "both markers present — content replaced",
                existing: "# Title\n\n<!-- wsp:begin -->\nold content\n<!-- wsp:end -->\n",
                new_section: "<!-- wsp:begin -->\nnew content\n<!-- wsp:end -->\n",
                want_contains: vec!["# Title\n\n", "new content"],
                want_not_contains: vec!["old content"],
            },
            Case {
                name: "user content before and after preserved",
                existing: "# My Notes\n\nCustom text\n\n<!-- wsp:begin -->\nold\n<!-- wsp:end -->\n\n## Footer\n",
                new_section: "<!-- wsp:begin -->\nnew\n<!-- wsp:end -->\n",
                want_contains: vec!["# My Notes\n\nCustom text\n\n", "new", "## Footer"],
                want_not_contains: vec!["old"],
            },
            Case {
                name: "only begin marker — appends",
                existing: "# Title\n<!-- wsp:begin -->\npartial\n",
                new_section: "<!-- wsp:begin -->\nnew\n<!-- wsp:end -->\n",
                want_contains: vec!["# Title\n<!-- wsp:begin -->\npartial\n", "new", MARKER_END],
                want_not_contains: vec![],
            },
            Case {
                name: "only end marker — appends",
                existing: "# Title\n<!-- wsp:end -->\n",
                new_section: "<!-- wsp:begin -->\nnew\n<!-- wsp:end -->\n",
                want_contains: vec!["# Title\n<!-- wsp:end -->\n", "new"],
                want_not_contains: vec![],
            },
            Case {
                name: "no markers — appends",
                existing: "# Title\n\nSome content\n",
                new_section: "<!-- wsp:begin -->\nnew\n<!-- wsp:end -->\n",
                want_contains: vec!["# Title\n\nSome content\n", "new"],
                want_not_contains: vec![],
            },
            Case {
                name: "inverted markers — appends",
                existing: "<!-- wsp:end -->\nstuff\n<!-- wsp:begin -->\n",
                new_section: "<!-- wsp:begin -->\nnew\n<!-- wsp:end -->\n",
                want_contains: vec!["<!-- wsp:end -->\nstuff\n<!-- wsp:begin -->\n", "new"],
                want_not_contains: vec![],
            },
            Case {
                name: "empty string — appends",
                existing: "",
                new_section: "<!-- wsp:begin -->\nnew\n<!-- wsp:end -->\n",
                want_contains: vec!["new"],
                want_not_contains: vec![],
            },
        ];

        for tc in &cases {
            let result = replace_marked_section(tc.existing, tc.new_section);
            for want in &tc.want_contains {
                assert!(
                    result.contains(want),
                    "case {:?}: expected to contain {:?}, got {:?}",
                    tc.name,
                    want,
                    result
                );
            }
            for not_want in &tc.want_not_contains {
                assert!(
                    !result.contains(not_want),
                    "case {:?}: expected NOT to contain {:?}, got {:?}",
                    tc.name,
                    not_want,
                    result
                );
            }
        }
    }

    // --- Content generation tests ---

    #[test]
    fn test_build_marked_section_content() {
        struct Case {
            name: &'static str,
            meta: Metadata,
            want_contains: Vec<&'static str>,
        }

        let cases = vec![
            Case {
                name: "single repo",
                meta: make_metadata("feat", "feat", &[("github.com/acme/api-gateway", None)]),
                want_contains: vec!["| github.com/acme/api-gateway | api-gateway |"],
            },
            Case {
                name: "multiple repos",
                meta: make_metadata(
                    "feat",
                    "jg/feat",
                    &[
                        ("github.com/acme/api-gateway", None),
                        ("github.com/acme/proto", None),
                    ],
                ),
                want_contains: vec![
                    "| Workspace | feat |",
                    "| Branch | jg/feat |",
                    "| github.com/acme/api-gateway | api-gateway |",
                    "| github.com/acme/proto | proto |",
                ],
            },
            Case {
                name: "custom dir names",
                meta: make_metadata_with_dirs(
                    "feat",
                    "feat",
                    &[("github.com/acme/api-gateway", None)],
                    &[("github.com/acme/api-gateway", "custom-dir")],
                ),
                want_contains: vec!["| github.com/acme/api-gateway | custom-dir |"],
            },
            Case {
                name: "empty repos — valid table with header only",
                meta: make_metadata("empty", "empty", &[]),
                want_contains: vec![
                    "**Multi-repo workspace.**",
                    "Do not assume the workspace root is a git repo",
                    "When spawning sub-agents, pass the full absolute path",
                    "| Repo | Directory |",
                    "## Workspace Boundary",
                    "Do not create, modify, or delete any files here",
                    "Only edit files inside the repo directories",
                    "## Per-Repo Conventions",
                    "## Quick Reference",
                    "## New Features",
                    "/wsp-new-feature",
                    "## Troubleshooting",
                    "/wsp-report",
                    "https://github.com/jganoff/wsp/issues",
                    "## Feedback Loop",
                ],
            },
        ];

        let tmp = tempfile::TempDir::new().unwrap();
        for tc in &cases {
            let result = build_marked_section(tmp.path(), &tc.meta);
            assert!(result.starts_with(MARKER_BEGIN), "case {:?}", tc.name);
            assert!(result.contains(MARKER_END), "case {:?}", tc.name);
            for want in &tc.want_contains {
                assert!(
                    result.contains(want),
                    "case {:?}: expected to contain {:?}, got:\n{}",
                    tc.name,
                    want,
                    result
                );
            }
        }
    }

    #[test]
    fn test_build_initial_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let meta = make_metadata("my-feat", "jg/my-feat", &[("github.com/acme/api", None)]);
        let section = build_marked_section(tmp.path(), &meta);
        let result = build_initial_file(&meta, &section);

        assert!(result.starts_with("# Workspace: my-feat\n"));
        assert!(result.contains("<!-- Add your project-specific notes"));
        assert!(result.contains(MARKER_BEGIN));
        assert!(result.contains(MARKER_END));
        assert!(result.contains("| github.com/acme/api | api |"));
    }

    #[test]
    fn test_go_work_section_present_when_file_exists() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("go.work"), "go 1.22\n").unwrap();
        let meta = make_metadata("feat", "feat", &[("github.com/acme/api", None)]);
        let result = build_marked_section(tmp.path(), &meta);
        assert!(
            result.contains("Go Module Build Notes"),
            "should include Go section when go.work exists"
        );
        assert!(result.contains("GOWORK=off"));
    }

    #[test]
    fn test_go_work_section_absent_without_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let meta = make_metadata("feat", "feat", &[("github.com/acme/api", None)]);
        let result = build_marked_section(tmp.path(), &meta);
        assert!(
            !result.contains("Go Module Build Notes"),
            "should not include Go section when go.work is absent"
        );
    }

    // --- Filesystem integration tests ---

    #[test]
    fn test_update_creates_agents_md_and_import_and_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        let meta = make_metadata("test-ws", "test-ws", &[("github.com/acme/api", None)]);

        update(ws_dir, &meta).unwrap();

        // AGENTS.md exists with expected content
        let content = fs::read_to_string(ws_dir.join("AGENTS.md")).unwrap();
        assert!(content.contains("# Workspace: test-ws"));
        assert!(content.contains(MARKER_BEGIN));
        assert!(content.contains("| github.com/acme/api | api |"));

        let claude_path = ws_dir.join("CLAUDE.md");
        assert!(fs::symlink_metadata(&claude_path).unwrap().is_file());
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), "@AGENTS.md\n");

        // Every bundled skill is installed under every harness directory
        for harness in [".claude", ".agents"] {
            for name in ["wsp-manage", "wsp-report", "wsp-new-feature"] {
                let path = ws_dir
                    .join(harness)
                    .join("skills")
                    .join(name)
                    .join("SKILL.md");
                let skill = fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("{}: {}", path.display(), e));
                assert!(
                    skill.contains(name),
                    "{} should mention {}",
                    path.display(),
                    name
                );
            }
        }
    }

    #[test]
    fn harness_skill_dirs_hold_identical_stubs_that_point_at_the_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        update(ws_dir, &make_metadata("ws", "ws", &[])).unwrap();

        assert_eq!(SKILLS.len(), 3);
        for (name, content) in SKILLS {
            for harness in [".claude", ".agents"] {
                let path = ws_dir
                    .join(harness)
                    .join("skills")
                    .join(name)
                    .join("SKILL.md");
                let installed = fs::read_to_string(&path).unwrap();
                assert_eq!(installed, stub(name, content), "{}", path.display());
                assert!(
                    installed.contains(&format!("wsp skill show {name}")),
                    "{}",
                    path.display()
                );
                assert!(
                    !installed.contains(bundled_skill(name).unwrap().body.lines().next().unwrap()),
                    "{} should not carry the skill text",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn a_stub_keeps_the_embedded_frontmatter() {
        for (name, content) in SKILLS {
            let embedded_lf = unix_newlines(content);
            let (embedded, _) = split_frontmatter(&embedded_lf);
            let installed_stub = stub(name, content);
            let (installed, _) = split_frontmatter(&installed_stub);
            assert_eq!(installed, embedded, "{name}");
            assert_eq!(
                frontmatter_value(installed, "name"),
                Some(name),
                "{name}: frontmatter name must match the directory"
            );
            assert!(
                frontmatter_value(installed, "description").is_some(),
                "{name}"
            );
        }
    }

    #[test]
    fn crlf_skill_text_is_read_like_lf() {
        let lf = "---\nname: demo\ndescription: A demo\n---\n\n# Demo\n\nBody.\n";
        let crlf = lf.replace('\n', "\r\n");
        assert_eq!(stub("demo", &crlf), stub("demo", lf));
        let (frontmatter, _) = split_frontmatter(lf);
        assert_eq!(frontmatter_value(frontmatter, "name"), Some("demo"));
        assert!(stub("demo", &crlf).contains("name: demo\ndescription: A demo\n"));
    }

    #[test]
    fn bundled_skill_serves_the_body_without_frontmatter() {
        let skill = bundled_skill("wsp-report").unwrap();
        assert_eq!(skill.name, "wsp-report");
        assert_eq!(
            skill.description,
            "Report a wsp issue on GitHub with full diagnostic context"
        );
        assert!(
            skill.body.starts_with("# Report a wsp Issue"),
            "{}",
            skill.body
        );
        assert!(!skill.body.contains("user_invocable"));
        assert!(bundled_skill("no-such-skill").is_none());
        assert_eq!(
            skill_names(),
            ["wsp-manage", "wsp-report", "wsp-new-feature"]
        );
    }

    #[test]
    fn update_restores_an_edited_skill_in_every_harness_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        let meta = make_metadata("ws", "ws", &[]);
        update(ws_dir, &meta).unwrap();

        for harness in [".claude", ".agents"] {
            fs::write(
                ws_dir.join(harness).join("skills/wsp-report/SKILL.md"),
                "edited",
            )
            .unwrap();
        }
        update(ws_dir, &meta).unwrap();

        for harness in [".claude", ".agents"] {
            let path = ws_dir.join(harness).join("skills/wsp-report/SKILL.md");
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                stub(SKILLS[1].0, SKILLS[1].1)
            );
        }
    }

    #[test]
    fn test_update_preserves_user_content() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        let meta = make_metadata("ws", "ws", &[("github.com/acme/api", None)]);

        // First creation
        update(ws_dir, &meta).unwrap();

        // Simulate user editing: add content before markers
        let agents_path = ws_dir.join("AGENTS.md");
        let original = fs::read_to_string(&agents_path).unwrap();
        let modified = original.replace(
            "<!-- Add your project-specific notes for AI agents here -->",
            "## My Custom Notes\n\nThis is my important context.",
        );
        fs::write(&agents_path, &modified).unwrap();

        // Add a repo (simulated by updating metadata) and re-run
        let meta2 = make_metadata(
            "ws",
            "ws",
            &[("github.com/acme/api", None), ("github.com/acme/web", None)],
        );
        update(ws_dir, &meta2).unwrap();

        let result = fs::read_to_string(&agents_path).unwrap();
        assert!(result.contains("## My Custom Notes"));
        assert!(result.contains("This is my important context."));
        assert!(result.contains("| github.com/acme/web | web |"));
    }

    #[test]
    fn test_update_appends_when_markers_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        let meta = make_metadata("ws", "ws", &[("github.com/acme/api", None)]);

        // Create initial file
        update(ws_dir, &meta).unwrap();

        // User removes markers entirely
        let agents_path = ws_dir.join("AGENTS.md");
        fs::write(&agents_path, "# My Custom File\n\nNo markers here.\n").unwrap();

        // Re-run update
        update(ws_dir, &meta).unwrap();

        let result = fs::read_to_string(&agents_path).unwrap();
        assert!(result.starts_with("# My Custom File\n\nNo markers here.\n"));
        assert!(result.contains(MARKER_BEGIN));
        assert!(result.contains(MARKER_END));
    }

    #[test]
    fn test_generated_symlink_migrates_to_import() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        if !symlinks_available(ws_dir) {
            return;
        }
        for broken in [false, true] {
            let agents_path = ws_dir.join("AGENTS.md");
            if !broken {
                fs::write(&agents_path, "original guidance").unwrap();
            }
            symlink_file("AGENTS.md", ws_dir.join("CLAUDE.md")).unwrap();
            ensure_claude_import(ws_dir).unwrap();
            assert!(
                fs::symlink_metadata(ws_dir.join("CLAUDE.md"))
                    .unwrap()
                    .is_file()
            );
            assert_eq!(
                fs::read_to_string(ws_dir.join("CLAUDE.md")).unwrap(),
                "@AGENTS.md\n"
            );
            if !broken {
                assert_eq!(
                    fs::read_to_string(&agents_path).unwrap(),
                    "original guidance"
                );
                fs::remove_file(&agents_path).unwrap();
            }
            fs::remove_file(ws_dir.join("CLAUDE.md")).unwrap();
        }
    }

    #[test]
    fn test_unrelated_claude_symlink_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        if !symlinks_available(ws_dir) {
            return;
        }
        symlink_file("custom.md", ws_dir.join("CLAUDE.md")).unwrap();
        let meta = make_metadata("ws", "ws", &[]);
        update(ws_dir, &meta).unwrap();
        assert_eq!(
            fs::read_link(ws_dir.join("CLAUDE.md")).unwrap(),
            Path::new("custom.md")
        );
    }

    #[test]
    fn test_regular_claude_md_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();

        // Create a regular CLAUDE.md file
        fs::write(ws_dir.join("CLAUDE.md"), "# My custom CLAUDE.md\n").unwrap();

        let meta = make_metadata("ws", "ws", &[]);
        update(ws_dir, &meta).unwrap();

        // Should still be a regular file with original content
        let link_meta = fs::symlink_metadata(ws_dir.join("CLAUDE.md")).unwrap();
        assert!(!link_meta.file_type().is_symlink());
        let content = fs::read_to_string(ws_dir.join("CLAUDE.md")).unwrap();
        assert_eq!(content, "# My custom CLAUDE.md\n");
    }

    #[test]
    fn test_empty_repos_generates_valid_table() {
        let tmp = tempfile::tempdir().unwrap();
        let ws_dir = tmp.path();
        let meta = make_metadata("empty-ws", "empty-ws", &[]);

        update(ws_dir, &meta).unwrap();

        let content = fs::read_to_string(ws_dir.join("AGENTS.md")).unwrap();
        assert!(content.contains("| Repo | Directory |"));
        assert!(content.contains(MARKER_BEGIN));
        assert!(content.contains(MARKER_END));
    }

    /// The oldest full `wsp-report` SKILL.md in git history. A workspace made
    /// by that release holds this text, so `--fix` must still repair it.
    const WSP_REPORT_OLDEST: &str = include_str!("skill_history_fixtures/wsp-report-0da04d9.md");

    #[test]
    fn a_past_release_copy_with_crlf_endings_is_still_a_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let dir = ws.join(".claude/skills/wsp-report");
        fs::create_dir_all(&dir).unwrap();
        let crlf = unix_newlines(WSP_REPORT_OLDEST).replace('\n', "\r\n");
        fs::write(dir.join("SKILL.md"), crlf).unwrap();

        let problems = skill_file_problems(ws);
        assert!(
            problems.contains(&(
                ".claude/skills/wsp-report/SKILL.md".to_string(),
                SkillFileProblem::Copy
            )),
            "a CRLF copy must be classified as an unedited copy: {problems:?}"
        );
    }

    #[test]
    fn a_past_release_copy_is_repaired_not_reported_as_an_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let dir = ws.join(".claude/skills/wsp-report");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), WSP_REPORT_OLDEST).unwrap();

        let problems = skill_file_problems(ws);
        assert!(
            problems.contains(&(
                ".claude/skills/wsp-report/SKILL.md".to_string(),
                SkillFileProblem::Copy
            )),
            "a past copy must be classified as an unedited copy: {problems:?}"
        );
        assert!(
            !problems
                .iter()
                .any(|(rel, p)| rel.contains("wsp-report") && *p == SkillFileProblem::Edited),
            "a past copy must not be reported as an edit: {problems:?}"
        );

        let written = repair_skill_files(ws).unwrap();
        assert!(written.contains(&".claude/skills/wsp-report/SKILL.md".to_string()));
        let stub_text = fs::read_to_string(dir.join("SKILL.md")).unwrap();
        assert_ne!(stub_text, WSP_REPORT_OLDEST);
        assert!(stub_text.contains("wsp skill show wsp-report"));
    }

    #[test]
    fn a_hand_edit_of_a_past_copy_is_still_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let dir = ws.join(".claude/skills/wsp-report");
        fs::create_dir_all(&dir).unwrap();
        let edited = format!("{WSP_REPORT_OLDEST}\nMy own note.\n");
        fs::write(dir.join("SKILL.md"), &edited).unwrap();

        let written = repair_skill_files(ws).unwrap();
        assert!(!written.contains(&".claude/skills/wsp-report/SKILL.md".to_string()));
        assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), edited);
    }
}
