//! Repositories that live on this machine's filesystem, end to end.
//!
//! Runs the real binary against real git repositories in a temp directory:
//! one directory has one identity however it is spelled, the workspace clone
//! looks like a normal clone of that path, and a moved repository fails closed.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const WSP: &str = env!("CARGO_BIN_EXE_wsp");

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit(dir: &Path, message: &str) {
    git(
        dir,
        &[
            "-c",
            "user.email=t@test.local",
            "-c",
            "user.name=T",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            message,
        ],
    );
}

impl Fixture {
    /// A working repo `src/work` with one commit and a bare copy `src/demo.git`.
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // Canonical, so paths compare equal to what wsp stores (macOS /var).
        let root = PathBuf::from(wsp_core::local_path::strip_verbatim(
            std::fs::canonicalize(tmp.path()).unwrap().to_str().unwrap(),
        ));
        let home = root.join("home");
        let data = root.join("data");
        let src = root.join("src");
        for d in [&home, &data, &src] {
            std::fs::create_dir_all(d).unwrap();
        }
        let work = src.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        commit(&work, "one");
        git(&src, &["clone", "-q", "--bare", "work", "demo.git"]);
        git(&work, &["remote", "add", "origin", "../demo.git"]);
        let f = Self {
            _tmp: tmp,
            root,
            home,
            data,
        };
        // Windows resolves the home directory from the account, not `HOME`, so
        // the default workspaces dir would be shared between tests.
        f.ok(&[
            "config",
            "set",
            "workspaces-dir",
            f.workspaces().to_str().unwrap(),
        ]);
        f
    }

    fn src(&self) -> PathBuf {
        self.root.join("src")
    }

    fn bare(&self) -> PathBuf {
        self.src().join("demo.git")
    }

    fn work(&self) -> PathBuf {
        self.src().join("work")
    }

    fn workspaces(&self) -> PathBuf {
        self.home.join("dev").join("workspaces")
    }

    fn wsp_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(WSP)
            .args(args)
            .current_dir(cwd)
            .env("XDG_DATA_HOME", &self.data)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("NO_COLOR", "1")
            .env_remove("WSP_PWD")
            .output()
            .unwrap()
    }

    fn wsp(&self, args: &[&str]) -> Output {
        self.wsp_in(&self.src(), args)
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.wsp(args);
        assert!(
            out.status.success(),
            "wsp {} failed: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.wsp(args);
        assert!(
            !out.status.success(),
            "wsp {} should have failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stderr).to_string()
    }

    fn registry(&self) -> Vec<serde_json::Value> {
        let out = self.wsp(&["registry", "ls", "--json"]);
        assert!(out.status.success());
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["repos"].as_array().unwrap().clone()
    }

    fn clone_dir(&self, ws: &str) -> PathBuf {
        self.workspaces().join(ws).join("demo")
    }
}

/// The URL wsp stores for a directory: forward slashes on every platform.
fn stored(path: &Path) -> String {
    wsp_core::local_path::stored_form(path.to_str().unwrap())
}

fn tree(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            out.push(e.path().display().to_string());
            if e.path().is_dir() {
                walk(&e.path(), out);
            }
        }
    }
    walk(dir, &mut out);
    out.sort();
    out
}

#[test]
fn every_spelling_of_one_directory_is_one_identity() {
    let f = Fixture::new();
    let abs = f.bare().display().to_string();
    let want_url = stored(&f.bare());
    f.ok(&["registry", "add", &abs]);
    let repos = f.registry();
    assert_eq!(repos.len(), 1, "{repos:?}");
    let id = repos[0]["identity"].as_str().unwrap().to_string();
    assert!(
        id.starts_with("local/") && id.ends_with("/demo"),
        "unexpected identity {id}"
    );
    assert_eq!(repos[0]["shortname"], "demo");
    assert_eq!(repos[0]["url"], want_url.as_str());

    let trailing = format!("{abs}/");
    let file_url = url::Url::from_directory_path(f.bare()).unwrap().to_string();
    let file_localhost = file_url.replacen("file://", "file://localhost", 1);
    let dotted = format!("{}/../src/demo.git", f.src().display());
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut spellings = vec![
        trailing,
        file_url,
        file_localhost,
        dotted,
        "./demo.git".to_string(),
        "../src/demo.git".to_string(),
    ];
    #[cfg(unix)]
    {
        // `~` is the account's home directory on Windows, not `HOME`.
        spellings.push("~/../src/demo.git".to_string());
        let link = f.root.join("link");
        std::os::unix::fs::symlink(f.bare(), &link).unwrap();
        spellings.push(link.display().to_string());
    }
    for raw in &spellings {
        let err = f.fail(&["registry", "add", raw]);
        assert!(
            err.contains("repo demo (local) already registered"),
            "{raw}: {err}"
        );
    }
    assert_eq!(f.registry().len(), 1);
}

#[test]
fn registering_names_the_stored_path_and_that_it_is_local() {
    let f = Fixture::new();
    let want = stored(&f.bare());
    let out = f.ok(&["registry", "add", &f.bare().display().to_string()]);
    assert!(out.contains(&format!("from {want}")), "{out}");
    assert!(out.contains("this machine only"), "{out}");
    let cfg = std::fs::read_to_string(f.data.join("wsp/config.yaml")).unwrap();
    assert!(cfg.contains(&format!("url: {want}")), "{cfg}");
}

/// Prose names a local repository `demo (local)`. The hash that keeps two paths
/// apart is for config, mirrors and `--json`, where the identity stays whole.
#[test]
fn human_output_names_a_local_repo_without_its_hash() {
    let f = Fixture::new();
    let bare = f.bare().display().to_string();
    let added = f.ok(&["registry", "add", &bare]);
    let id = f.registry()[0]["identity"].as_str().unwrap().to_string();
    let hash = id.split('/').nth(1).unwrap().to_string();
    assert_eq!(hash.len(), 12, "{id}");

    let created = f.ok(&["new", "ws", "demo"]);
    let second = f.ok(&["new", "ws2", "demo"]);
    let moved = f.src().join("moved.git");
    std::fs::rename(f.bare(), &moved).unwrap();
    let doctor = f.wsp(&["doctor"]);
    let doctor = String::from_utf8_lossy(&doctor.stderr).to_string();
    let doctor_json = f.wsp(&["doctor", "--json"]);
    let doctor_json = String::from_utf8_lossy(&doctor_json.stdout).to_string();
    std::fs::rename(&moved, f.bare()).unwrap();
    let removed = f.ok(&["registry", "rm", "demo"]);

    for (what, out) in [
        ("registry add", &added),
        ("new", &created),
        ("second new", &second),
        ("registry rm", &removed),
    ] {
        assert!(out.contains("demo (local)"), "{what}: {out}");
        assert!(!out.contains(&hash), "{what} shows the hash: {out}");
    }
    assert!(added.contains("Registered demo (local) from "), "{added}");
    assert!(removed.contains("Removed demo (local)"), "{removed}");

    // The warning names the repo plainly, and the recovery commands still carry
    // the identity the user has to type.
    assert!(
        doctor.contains("demo (local): local repo path missing"),
        "{doctor}"
    );
    assert!(
        doctor.contains(&format!("wsp registry rm {id}")),
        "{doctor}"
    );

    // Structured output is unchanged.
    assert!(doctor_json.contains(&id), "{doctor_json}");
    let v: serde_json::Value = serde_json::from_str(&doctor_json).unwrap();
    let check = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "local-repo-missing")
        .unwrap();
    assert_eq!(check["details"]["identity"], id.as_str());
}

#[test]
fn json_output_keeps_the_whole_local_identity() {
    let f = Fixture::new();
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    let id = f.registry()[0]["identity"].as_str().unwrap().to_string();
    assert!(id.starts_with("local/") && id.ends_with("/demo"), "{id}");
    f.ok(&["new", "ws", "demo"]);
    let ws = f.workspaces().join("ws");
    let out = f.wsp_in(&ws, &["repo", "ls", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["repos"][0]["identity"], id.as_str(), "{v}");
}

#[test]
fn a_workspace_clone_is_a_plain_clone_of_the_path() {
    let f = Fixture::new();
    let abs = stored(&f.bare());
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);

    let clone = f.clone_dir("ws");
    // Tenet 1: origin is the user's path, there is no other remote, and
    // nothing of wsp's leaks into the clone.
    assert_eq!(git(&clone, &["remote"]), "origin");
    assert_eq!(git(&clone, &["remote", "get-url", "origin"]), abs);
    let config = git(&clone, &["config", "--local", "--list"]);
    assert!(!config.contains("wsp"), "{config}");
    assert!(
        !config.contains(&f.data.display().to_string()),
        "mirror path leaked: {config}"
    );
    assert!(
        !git(&clone, &["for-each-ref"]).contains("wsp"),
        "wsp ref in clone"
    );
}

/// The blank lines after the change are context in git's patch, so a diff that
/// loses them is a corrupt patch.
#[test]
fn diff_and_log_keep_whitespace_that_git_printed() {
    let f = Fixture::new();
    std::fs::write(f.work().join("notes"), "one\ntwo\n\n\n\n").unwrap();
    git(&f.work(), &["add", "notes"]);
    commit(&f.work(), "notes");
    git(&f.work(), &["push", "-q", "origin", "main"]);
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);
    let clone = f.clone_dir("ws");
    std::fs::write(clone.join("notes"), "one\nTWO\n\n\n\n").unwrap();

    let out = f.wsp_in(&clone, &["diff", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let diff = v["repos"][0]["diff"].as_str().unwrap();
    assert!(diff.ends_with("+TWO\n \n \n "), "{diff:?}");
    let patch = f.root.join("json.patch");
    std::fs::write(&patch, format!("{diff}\n")).unwrap();
    git(
        &clone,
        &["apply", "--check", "--reverse", patch.to_str().unwrap()],
    );

    let out = f.wsp_in(&clone, &["diff"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text, format!("==> [demo]\n{diff}\n"));

    let out = f.wsp_in(&clone, &["log", "--json", "--", "-1", "--format=  %s  "]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["repos"][0]["raw"], "  notes  ", "{v}");
}

#[test]
fn sync_brings_in_new_commits_from_the_source() {
    let f = Fixture::new();
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);

    commit(&f.work(), "two");
    git(&f.work(), &["push", "-q", "origin", "main"]);
    let out = f.ok(&["sync", "ws"]);
    assert!(out.contains("fast-forwarded 1 commit"), "{out}");
    assert!(git(&f.clone_dir("ws"), &["log", "--format=%s"]).contains("two"));
}

#[test]
fn removal_is_blocked_by_unpushed_work_and_allowed_once_it_is_pushed() {
    let f = Fixture::new();
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);
    let clone = f.clone_dir("ws");

    commit(&clone, "local only");
    let err = f.fail(&["rm", "ws", "--yes"]);
    assert!(err.contains("unsaved work"), "{err}");
    assert!(err.contains("unmerged branch"), "{err}");
    assert!(clone.is_dir(), "workspace was removed despite unsaved work");

    git(&clone, &["push", "-q", "origin", "HEAD:refs/heads/ws"]);
    let out = f.ok(&["rm", "ws", "--yes"]);
    assert!(out.contains("removed"), "{out}");
    assert!(!clone.exists());
}

#[test]
fn a_moved_repository_fails_closed_and_doctor_says_how_to_recover() {
    let f = Fixture::new();
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);
    let id = f.registry()[0]["identity"].as_str().unwrap().to_string();

    let moved = f.src().join("moved.git");
    std::fs::rename(f.bare(), &moved).unwrap();

    // Sync reports the failure for that repo and exits non-zero; the mirror
    // and the clone survive.
    let out = f.wsp(&["sync", "ws"]);
    assert!(!out.status.success(), "sync of a vanished source succeeded");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("does not appear to be a git repository"),
        "{text}"
    );
    assert!(f.clone_dir("ws").is_dir());
    assert!(
        f.data
            .join("wsp/mirrors")
            .join(&id)
            .parent()
            .unwrap()
            .is_dir()
    );

    let out = f.wsp(&["doctor", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let check = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "local-repo-missing")
        .unwrap_or_else(|| panic!("no local-repo-missing check: {v}"));
    assert_eq!(check["status"], "warn");
    let msg = check["message"].as_str().unwrap();
    assert!(
        msg.contains(&id) && msg.contains("wsp registry add"),
        "{msg}"
    );

    // The documented recovery works.
    f.ok(&["registry", "rm", &id]);
    f.ok(&["registry", "add", &moved.display().to_string()]);
    let new_id = f
        .registry()
        .iter()
        .map(|r| r["identity"].as_str().unwrap().to_string())
        .next()
        .unwrap();
    assert_ne!(new_id, id);
    git(
        &f.clone_dir("ws"),
        &["remote", "set-url", "origin", &moved.display().to_string()],
    );
    let ws = f.workspaces().join("ws");
    let fixed = f.wsp_in(&ws, &["doctor", "--fix"]);
    assert!(
        String::from_utf8_lossy(&fixed.stderr).contains(&new_id),
        "{}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    let out = f.wsp_in(&ws, &["sync"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_relative_origin_in_a_clone_fails_closed() {
    let f = Fixture::new();
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);
    git(
        &f.clone_dir("ws"),
        &["remote", "set-url", "origin", "../../../../src/demo.git"],
    );
    let out = f.wsp(&["sync", "ws"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("is a local path that is not absolute"),
        "{text}"
    );
}

#[test]
fn repo_add_registers_and_adds_a_path_from_inside_a_workspace() {
    let f = Fixture::new();
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);
    let other = f.src().join("other.git");
    git(&f.src(), &["clone", "-q", "--bare", "work", "other.git"]);

    let ws = f.workspaces().join("ws");
    let out = f.wsp_in(&ws, &["repo", "add", "../../../../src/other.git"]);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let ids: Vec<String> = f
        .registry()
        .iter()
        .map(|r| r["identity"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    let clone = ws.join("other");
    assert_eq!(
        git(&clone, &["remote", "get-url", "origin"]),
        stored(&other)
    );
}

#[cfg(unix)]
#[test]
fn a_path_with_awkward_characters_gets_a_safe_name() {
    let f = Fixture::new();
    let odd = f.src().join("my repo@v1:x.git");
    git(
        &f.src(),
        &["clone", "-q", "--bare", "work", "my repo@v1:x.git"],
    );
    f.ok(&["registry", "add", &odd.display().to_string()]);
    let repos = f.registry();
    let id = repos[0]["identity"].as_str().unwrap();
    assert!(id.ends_with("/my_repo_v1_x"), "{id}");
    assert_eq!(repos[0]["url"], stored(&odd).as_str());
    f.ok(&["new", "ws", "my_repo_v1_x"]);
}

#[test]
fn refused_inputs_say_why_and_write_nothing() {
    let f = Fixture::new();
    let data_before = tree(&f.data);
    let cases: [(String, &str); 6] = [
        ("./missing.git".into(), "cannot be used"),
        (
            "git@local:abc/demo.git".into(),
            "reserved for local repositories",
        ),
        (
            "https://local/abc/demo".into(),
            "reserved for local repositories",
        ),
        ("~other/demo.git".into(), "only a bare ~"),
        ("file:relative/demo.git".into(), "not an absolute path"),
        (
            f.work().join("README").display().to_string(),
            "cannot be used",
        ),
    ];
    for (input, want) in &cases {
        let err = f.fail(&["registry", "add", input]);
        assert!(err.contains(want), "{input}: {err}");
    }
    assert_eq!(tree(&f.data), data_before, "data dir was written");
    assert_eq!(tree(&f.home), Vec::<String>::new(), "HOME was written");
}

#[test]
fn a_directory_that_is_not_a_repository_is_refused_cleanly() {
    let f = Fixture::new();
    let plain = f.src().join("plain");
    let inside_a_repo = f.work().join("sub");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(&inside_a_repo).unwrap();
    let data_before = tree(&f.data);
    for dir in [plain, inside_a_repo] {
        let input = dir.display().to_string();
        let err = f.fail(&["registry", "add", &input]);
        assert!(err.contains("is not a Git repository"), "{input}: {err}");
        assert!(!err.contains("fatal:"), "{input}: {err}");
        assert!(!err.contains(".wsp-clone-"), "{input}: {err}");
    }
    assert_eq!(tree(&f.data), data_before, "a failed add left files behind");
}

#[test]
fn a_bare_directory_name_suggests_the_dotted_form() {
    let f = Fixture::new();
    let err = f.fail(&["registry", "add", "demo.git"]);
    assert!(err.contains("./demo.git"), "{err}");
}

#[test]
fn wsps_own_directories_are_not_registrable() {
    let f = Fixture::new();
    f.ok(&["registry", "add", &f.bare().display().to_string()]);
    f.ok(&["new", "ws", "demo"]);
    let mirrors = f.data.join("wsp/mirrors");
    let mirror = std::fs::read_dir(mirrors.join("local"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("demo.git");
    for inside in [mirror, f.clone_dir("ws")] {
        let err = f.fail(&["registry", "add", &inside.display().to_string()]);
        assert!(err.contains("inside wsp's own directory"), "{err}");
    }
}
