//! `wsp registry mv` end to end: the real binary against real repositories,
//! reached through hosted URLs that Git's `insteadOf` maps to local ones.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const WSP: &str = env!("CARGO_BIN_EXE_wsp");
const OLD: &str = "test.local/old/demo";
const NEW: &str = "test.local/new/demo";

struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.email=t@test.local",
            "-c",
            "user.name=T",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

impl World {
    /// `hosts/old/demo.git` is registered over https; `hosts/new/demo.git` is
    /// the same repository with one more commit; `hosts/other/demo.git` is an
    /// unrelated one.
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = PathBuf::from(wsp_core::local_path::strip_verbatim(
            std::fs::canonicalize(tmp.path()).unwrap().to_str().unwrap(),
        ));
        let hosts = root.join("hosts");
        for dir in [
            "home",
            "src",
            "unrelated",
            "hosts/old",
            "hosts/new",
            "hosts/other",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let bare = |from: &str, owner: &str| {
            let to = hosts.join(owner).join("demo.git");
            git(
                &root,
                &["clone", "-q", "--bare", from, to.to_str().unwrap()],
            );
        };
        for (dir, message) in [("src", "one"), ("unrelated", "unrelated")] {
            git(&root.join(dir), &["init", "-q", "-b", "main"]);
            git(
                &root.join(dir),
                &["commit", "-q", "--allow-empty", "-m", message],
            );
        }
        bare("src", "old");
        git(
            &root.join("src"),
            &["commit", "-q", "--allow-empty", "-m", "after the move"],
        );
        bare("src", "new");
        bare("unrelated", "other");

        let base = url::Url::from_file_path(&hosts).unwrap();
        std::fs::write(
            root.join("gitconfig"),
            format!(
                "[url \"{base}/\"]\n\tinsteadOf = https://test.local/\n\tinsteadOf = git@test.local:\n"
            ),
        )
        .unwrap();
        let w = Self { _tmp: tmp, root };
        let workspaces = w.root.join("ws");
        w.ok(&[
            "config",
            "set",
            "workspaces-dir",
            workspaces.to_str().unwrap(),
        ]);
        w.ok(&["registry", "add", "https://test.local/old/demo.git"]);
        w
    }

    fn wsp(&self, args: &[&str]) -> Output {
        Command::new(WSP)
            .args(args)
            .current_dir(&self.root)
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("NO_COLOR", "1")
            .env_remove("WSP_PWD")
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.wsp(args);
        assert!(out.status.success(), "wsp {args:?}: {}", text(&out));
        text(&out)
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.wsp(args);
        assert!(!out.status.success(), "wsp {args:?}: {}", text(&out));
        text(&out)
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_slice(&self.wsp(args).stdout).unwrap()
    }

    fn registered(&self) -> Vec<String> {
        self.json(&["registry", "ls", "--json"])["repos"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| format!("{} {}", r["identity"], r["url"]).replace('"', ""))
            .collect()
    }

    fn clone_dir(&self, ws: &str) -> PathBuf {
        self.root.join("ws").join(ws).join("demo")
    }

    fn origin(&self, ws: &str) -> String {
        git(
            &self.clone_dir(ws),
            &["config", "--local", "remote.origin.url"],
        )
    }

    fn data(&self, path: &str) -> PathBuf {
        self.root.join("data/wsp").join(path)
    }

    fn read(&self, path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }
}

#[test]
fn everything_that_named_the_old_address_names_the_new_one() {
    let w = World::new();
    w.ok(&["new", "feature", "demo"]);
    w.ok(&["new", "bystander", "--empty"]);
    w.ok(&["template", "new", "tpl", "demo"]);
    w.ok(&["config", "set", &format!("progress.repos.{OLD}"), "native"]);
    w.ok(&[
        "repo",
        "setup-commands",
        "add",
        OLD,
        "--registry",
        "--",
        "true",
    ]);
    std::fs::write(
        w.data("approvals.yaml"),
        format!(
            "entries:\n- identity: {OLD}\n  commands_hash: abc\n  decision: always\n  \
             approved_at: 2026-01-01T00:00:00Z\n"
        ),
    )
    .unwrap();
    // The user's own choices in the clone: ssh, a push address, unsaved work.
    let clone = w.clone_dir("feature");
    for args in [
        ["remote", "set-url", "origin", "git@test.local:old/demo.git"].as_slice(),
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "git@test.local:old/demo",
        ],
    ] {
        git(&clone, args);
    }
    std::fs::write(clone.join("unsaved.txt"), "work").unwrap();

    let moved = w.json(&["registry", "mv", "demo", "new/demo", "--json"]);

    assert_eq!(
        moved,
        serde_json::json!({
            "from": OLD,
            "to": NEW,
            "url": "https://test.local/new/demo.git",
            "workspaces": ["feature"],
            "templates": ["tpl"],
        })
    );
    assert_eq!(
        w.registered(),
        [format!("{NEW} https://test.local/new/demo.git")]
    );
    assert_eq!(w.origin("feature"), "git@test.local:new/demo.git");
    assert_eq!(
        git(&clone, &["config", "--local", "remote.origin.pushurl"]),
        "git@test.local:new/demo"
    );
    assert_eq!(w.read(&clone.join("unsaved.txt")), "work");
    assert!(w.data("mirrors/test.local/new/demo.git").is_dir());
    assert!(!w.data("mirrors/test.local/old/demo.git").exists());

    let config = w.read(&w.data("config.yaml"));
    assert!(config.contains(&format!("{NEW}: native")), "{config}");
    assert!(config.contains("setup_commands"), "{config}");
    let agents = w.root.join("ws/feature/AGENTS.md");
    for file in [
        w.data("config.yaml"),
        w.data("approvals.yaml"),
        w.data("templates/tpl.yaml"),
        agents,
    ] {
        let body = w.read(&file);
        assert!(body.contains("new/demo"), "{}: {body}", file.display());
        assert!(!body.contains("old/demo"), "{}: {body}", file.display());
    }

    // `sync` skips a dirty clone.
    std::fs::remove_file(clone.join("unsaved.txt")).unwrap();
    let synced = w.ok(&["sync", "feature"]);
    assert!(
        git(&clone, &["log", "--format=%s"]).contains("after the move"),
        "{synced}"
    );
    let members = w.json(&["st", "feature", "--json"]).to_string();
    assert!(members.contains(NEW) && !members.contains(OLD), "{members}");
}

#[test]
fn an_address_that_is_not_the_same_repository_changes_nothing_unless_forced() {
    let w = World::new();
    w.ok(&["new", "feature", "demo"]);
    let before = w.registered();
    for (destination, reason) in [
        ("other/demo", "shares no commits"),
        ("absent/demo", "nothing was changed: git"),
        ("old/demo", "already at that address"),
    ] {
        let error = w.fail(&["registry", "mv", "demo", destination]);
        assert!(error.contains(reason), "{destination}: {error}");
        assert_eq!(w.registered(), before, "{destination}");
        assert_eq!(w.origin("feature"), "https://test.local/old/demo.git");
        assert!(w.data("mirrors/test.local/old/demo.git").is_dir());
    }
    assert!(!w.data("mirrors/test.local/other/demo.git").exists());

    // Without the old mirror there is nothing to compare against.
    std::fs::rename(w.data("mirrors/test.local/old"), w.root.join("aside")).unwrap();
    let error = w.fail(&["registry", "mv", "demo", "new/demo"]);
    assert!(error.contains("is missing"), "{error}");
    std::fs::rename(w.root.join("aside"), w.data("mirrors/test.local/old")).unwrap();

    w.ok(&["registry", "mv", "demo", "other/demo", "--force"]);
    assert_eq!(w.origin("feature"), "https://test.local/other/demo.git");
}

#[test]
fn a_registered_destination_is_refused() {
    let w = World::new();
    w.ok(&["registry", "add", "https://test.local/new/demo.git"]);
    let before = w.registered();
    let error = w.fail(&["registry", "mv", OLD, "new/demo"]);
    assert!(
        error.contains(&format!("wsp registry rm {NEW}")),
        "no way forward named: {error}"
    );
    assert_eq!(w.registered(), before);
}

#[test]
fn a_clone_the_user_pointed_elsewhere_is_reported_and_left_alone() {
    let w = World::new();
    w.ok(&["new", "forked", "demo"]);
    w.ok(&["new", "plain", "demo"]);
    let fork = "https://test.local/fork/demo.git";
    git(
        &w.clone_dir("forked"),
        &["remote", "set-url", "origin", fork],
    );

    let out = w.wsp(&["registry", "mv", "demo", "new/demo", "--json"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let moved: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(moved["workspaces"], serde_json::json!(["plain"]));
    assert_eq!(moved["failed"][0]["kind"], "workspace");
    assert_eq!(moved["failed"][0]["name"], "forked");
    assert_eq!(w.origin("forked"), fork);
    assert_eq!(w.origin("plain"), "https://test.local/new/demo.git");
}

/// The registry entry switches last, so the same command finishes the job.
#[test]
fn an_interrupted_move_finishes_when_run_again() {
    let w = World::new();
    w.ok(&["new", "done", "demo"]);
    w.ok(&["new", "half", "demo"]);
    let old_mirror = w.data("mirrors/test.local/old/demo.git");
    let config = w.read(&w.data("config.yaml"));
    let half = w.root.join("ws/half/.wsp.yaml");
    let half_metadata = w.read(&half);
    w.ok(&["registry", "mv", "demo", "new/demo"]);

    // Back to the moment before `half` was re-keyed: its origin has moved, its
    // metadata, the registry and the old mirror have not.
    git(
        &w.root,
        &[
            "clone",
            "-q",
            "--bare",
            "hosts/old/demo.git",
            old_mirror.to_str().unwrap(),
        ],
    );
    std::fs::write(w.data("config.yaml"), config).unwrap();
    std::fs::write(&half, half_metadata).unwrap();

    let moved = w.json(&["registry", "mv", "demo", "new/demo", "--json"]);

    assert_eq!(moved["workspaces"], serde_json::json!(["half"]), "{moved}");
    assert_eq!(moved["failed"], serde_json::Value::Null, "{moved}");
    assert_eq!(
        w.registered(),
        [format!("{NEW} https://test.local/new/demo.git")]
    );
    assert!(!old_mirror.exists());
}
