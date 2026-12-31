//! An interrupted `wsp sync` must not leave the clone looking like it has
//! uncommitted work, and a clone that already looks that way must recover.
//!
//! The kill tests stop the real binary at a chosen Git command rather than
//! after a delay: a `git` wrapper on `PATH` reports that the command started
//! and then holds it, so wsp is always killed at the same point.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const WSP: &str = env!("CARGO_BIN_EXE_wsp");

/// Holds `git $WSP_TEST_HOLD_AT` when it works on the clone, by its directory
/// or by an argument. The mirror fetch runs the same commands and passes.
const GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "$WSP_TEST_HOLD_AT" ]; then
    case "$PWD $*" in
    *"$WSP_TEST_CLONE"*)
        : > "$WSP_TEST_CONTROL/reached"
        while [ -d "$WSP_TEST_CONTROL" ] && [ ! -e "$WSP_TEST_CONTROL/release" ]; do
            sleep 0.05
        done
        exit 1
        ;;
    esac
fi
PATH=$WSP_TEST_REAL_PATH exec git "$@"
"#;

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

/// Kills the child if an assertion fails while it is held.
struct Held(Child);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let f = Self { _tmp: tmp, root };
        for dir in ["home", "data", "bin"] {
            fs::create_dir(f.root.join(dir)).unwrap();
        }
        let wrapper = f.root.join("bin/git");
        fs::write(&wrapper, GIT_WRAPPER).unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

        git(&f.root, &["init", "-q", "-b", "main", "work"]);
        fs::write(f.root.join("work/file"), "one\n").unwrap();
        git(&f.work(), &["add", "file"]);
        git(&f.work(), &["commit", "-qm", "one"]);
        git(&f.root, &["clone", "-q", "--bare", "work", "app.git"]);
        git(&f.work(), &["remote", "add", "origin", "../app.git"]);

        let workspaces = f.root.join("workspaces");
        f.ok(&[
            "config",
            "set",
            "workspaces-dir",
            workspaces.to_str().unwrap(),
        ]);
        f.ok(&["registry", "add", f.root.join("app.git").to_str().unwrap()]);
        f
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn workspace_dir(&self, name: &str) -> PathBuf {
        self.root.join("workspaces").join(name)
    }

    fn command_in(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(WSP);
        command
            .args(args)
            .current_dir(cwd)
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("HOME", self.root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("NO_COLOR", "1")
            .env_remove("WSP_PWD")
            .stdin(Stdio::null());
        command
    }

    fn wsp(&self, args: &[&str]) -> Output {
        self.command_in(&self.root, args).output().unwrap()
    }

    /// `wsp repo rm` finds its workspace from the current directory.
    fn repo_rm(&self, workspace: &str) -> Output {
        self.command_in(&self.workspace_dir(workspace), &["repo", "rm", "app"])
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.wsp(args);
        assert!(
            out.status.success(),
            "wsp {} failed: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// Create a workspace and return its clone.
    fn workspace(&self, name: &str) -> PathBuf {
        self.ok(&["new", name, "app"]);
        self.workspace_dir(name).join("app")
    }

    /// Publish a commit, so that the next fetch has objects to import.
    fn advance_upstream(&self, content: &str) -> String {
        fs::write(self.work().join("file"), content).unwrap();
        git(&self.work(), &["commit", "-qam", content]);
        git(&self.work(), &["push", "-q", "origin", "main"]);
        git(&self.work(), &["rev-parse", "HEAD"])
    }

    /// Run `wsp sync` and SIGKILL it while Git runs `hold_at` for the clone.
    fn kill_sync_at(&self, workspace: &str, clone: &Path, hold_at: &str) {
        let control = self.root.join("control");
        fs::create_dir(&control).unwrap();
        let real_path = std::env::var("PATH").unwrap();
        let mut sync = Held(
            self.command_in(&self.root, &["sync", workspace])
                .env(
                    "PATH",
                    format!("{}:{real_path}", self.root.join("bin").display()),
                )
                .env("WSP_TEST_REAL_PATH", &real_path)
                .env("WSP_TEST_CLONE", clone)
                .env("WSP_TEST_CONTROL", &control)
                .env("WSP_TEST_HOLD_AT", hold_at)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        while !control.join("reached").exists() {
            if let Some(status) = sync.0.try_wait().unwrap() {
                panic!("sync ended before `git {hold_at}` ran: {status}");
            }
            assert!(
                Instant::now() < deadline,
                "sync never reached `git {hold_at}`"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        sync.0.kill().unwrap();
        sync.0.wait().unwrap();
        // Without the control directory the held wrapper exits.
        fs::remove_dir_all(&control).unwrap();
    }
}

fn stages(git_dir: &Path) -> Vec<String> {
    fs::read_dir(git_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("wsp-fetch-"))
        .collect()
}

fn assert_synced(out: &Output, context: &str) {
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let repo = &json["repos"][0];
    assert_eq!(repo["status"], "ok", "{context}: {json}");
    assert_eq!(repo["action"], "rebase onto origin/main", "{context}");
}

/// Reproduce a stage of wsp 0.23 as an interrupted fetch leaves it.
fn leave_legacy_stage(clone: &Path) -> PathBuf {
    let stage = clone.join(".wsp-fetch-AbC123");
    git(clone, &["init", "-q", "--bare", ".wsp-fetch-AbC123"]);
    fs::write(
        stage.join("objects/info/alternates"),
        format!("\"{}\"\n", clone.join(".git/objects").display()),
    )
    .unwrap();
    fs::write(stage.join("FETCH_HEAD"), "").unwrap();
    fs::write(stage.join("objects/pack/tmp_pack_x"), "partial").unwrap();
    assert_eq!(
        git(clone, &["status", "--porcelain"]),
        "?? .wsp-fetch-AbC123/"
    );
    stage
}

#[test]
fn a_sync_killed_at_any_point_leaves_the_clone_clean() {
    let f = Fixture::new();
    let clone = f.workspace("dev");
    // Every Git command that writes while a fetch into the clone is staged.
    for hold_at in [
        "fetch",
        "init",
        "count-objects",
        "repack",
        "index-pack",
        "update-ref",
    ] {
        let upstream = f.advance_upstream(hold_at);
        f.kill_sync_at("dev", &clone, hold_at);

        assert_eq!(
            git(&clone, &["status", "--porcelain"]),
            "",
            "killed at {hold_at}"
        );
        let left = stages(&clone.join(".git"));
        assert_eq!(left.len(), 1, "killed at {hold_at} mid-fetch: {left:?}");

        assert_synced(&f.ok(&["sync", "dev", "--json"]), hold_at);
        assert_eq!(git(&clone, &["rev-parse", "HEAD"]), upstream, "{hold_at}");
        assert_eq!(
            stages(&clone.join(".git")),
            Vec::<String>::new(),
            "the sync after a kill at {hold_at} must reclaim the stage"
        );
    }

    f.advance_upstream("last");
    f.kill_sync_at("dev", &clone, "fetch");
    let out = f.repo_rm("dev");
    assert!(!clone.exists(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_stage_left_in_the_working_tree_blocks_no_command() {
    let f = Fixture::new();
    let clone = f.workspace("dev");
    let stage = leave_legacy_stage(&clone);

    let preview = f.ok(&["sync", "dev", "--dry-run", "--json"]);
    assert_synced(&preview, "dry run");
    let upstream = f.advance_upstream("two");
    assert_synced(&f.ok(&["sync", "dev", "--json"]), "sync");
    assert_eq!(git(&clone, &["rev-parse", "HEAD"]), upstream);
    // An older wsp may still be fetching into it, so nothing may be missing.
    for kept in ["HEAD", "FETCH_HEAD", "objects/pack/tmp_pack_x"] {
        assert!(stage.join(kept).exists(), "{kept} was removed");
    }

    let clone = f.workspace("repo-rm");
    leave_legacy_stage(&clone);
    let out = f.repo_rm("repo-rm");
    assert!(!clone.exists(), "{}", String::from_utf8_lossy(&out.stderr));

    let clone = f.workspace("rm");
    leave_legacy_stage(&clone);
    f.ok(&["rm", "rm"]);
    assert!(!clone.exists());
}

#[test]
fn files_wsp_did_not_create_still_block() {
    let f = Fixture::new();
    let clone = f.workspace("dev");
    let stage = leave_legacy_stage(&clone);
    fs::write(stage.join("notes.txt"), "mine\n").unwrap();

    let out = f.wsp(&["sync", "dev", "--json"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("uncommitted changes (1 file(s))"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    for out in [f.repo_rm("dev"), f.wsp(&["rm", "dev"])] {
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("uncommitted changes"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(
        fs::read_to_string(stage.join("notes.txt")).unwrap(),
        "mine\n"
    );
}
