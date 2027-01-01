//! State written by a newer wsp: this wsp keeps what it does not understand and
//! refuses to rewrite what it cannot read. Both run against the real binary,
//! because the guard and the round trip meet only in the commands.
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

struct Fixture {
    tmp: tempfile::TempDir,
    data_home: PathBuf,
    metadata: PathBuf,
}

impl Fixture {
    fn new(metadata_extra: &str, config_extra: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data_home = tmp.path().join("data");
        let data_dir = data_home.join("wsp");
        let workspaces = tmp.path().join("workspaces");
        let ws = workspaces.join("other");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&ws).unwrap();
        fs::write(
            data_dir.join("config.yaml"),
            format!("workspaces_dir: {}\n{config_extra}", workspaces.display()),
        )
        .unwrap();
        let metadata = ws.join(".wsp.yaml");
        fs::write(
            &metadata,
            format!("name: other\nbranch: other\ncreated: 2024-01-01T00:00:00Z\nrepos: {{}}\n{metadata_extra}"),
        )
        .unwrap();
        Self {
            tmp,
            data_home,
            metadata,
        }
    }

    fn config(&self) -> PathBuf {
        self.data_home.join("wsp/config.yaml")
    }

    /// Runs from outside any workspace, so the workspace is found by name.
    fn wsp(&self, args: &[&str]) -> std::process::Output {
        let elsewhere: &Path = self.tmp.path();
        Command::cargo_bin("wsp")
            .unwrap()
            .current_dir(elsewhere)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("NO_COLOR", "1")
            .args(args)
            .output()
            .unwrap()
    }
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn describe_by_name_keeps_keys_a_newer_wsp_added() {
    let fx = Fixture::new("future_field:\n  keep: me\n", "");

    let out = fx.wsp(&["describe", "other", "--", "hello"]);

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let written = fs::read_to_string(&fx.metadata).unwrap();
    assert!(written.contains("description: hello"), "{written}");
    assert!(
        written.contains("future_field:") && written.contains("keep: me"),
        "unknown key was dropped:\n{written}"
    );
}

#[test]
fn config_set_keeps_keys_a_newer_wsp_added() {
    let fx = Fixture::new("", "future_setting:\n  keep: me\n");

    let out = fx.wsp(&["config", "set", "branch-prefix", "feat"]);

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let written = fs::read_to_string(fx.config()).unwrap();
    assert!(written.contains("branch_prefix: feat"), "{written}");
    assert!(
        written.contains("future_setting:") && written.contains("keep: me"),
        "unknown key was dropped:\n{written}"
    );
}

#[test]
fn describe_by_name_refuses_metadata_from_a_newer_wsp() {
    let fx = Fixture::new("version: 99\nfuture_field: keep\n", "");
    let before = fs::read(&fx.metadata).unwrap();

    let out = fx.wsp(&["describe", "other", "--", "hello"]);

    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("workspace metadata version 99 is unsupported"),
        "stderr: {}",
        stderr(&out)
    );
    assert_eq!(
        fs::read(&fx.metadata).unwrap(),
        before,
        "file was rewritten"
    );
}

#[test]
fn config_set_refuses_a_config_from_a_newer_wsp() {
    let fx = Fixture::new("", "version: 99\nfuture_setting: keep\n");
    let before = fs::read(fx.config()).unwrap();

    let out = fx.wsp(&["config", "set", "branch-prefix", "feat"]);

    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("invalid global configuration"),
        "stderr: {}",
        stderr(&out)
    );
    assert_eq!(fs::read(fx.config()).unwrap(), before, "file was rewritten");
}

/// The outer message only says the config was refused. What to do about it is
/// in the cause: upgrade wsp, or fix the line the parser names.
#[test]
fn a_refused_config_says_why() {
    for (config, why) in [
        ("version: 99\n", "upgrade wsp before using this"),
        ("repos: [\n", "line 2"),
    ] {
        let fx = Fixture::new("", config);

        let out = fx.wsp(&["ls"]);
        let text = stderr(&out);
        assert!(!out.status.success(), "{config:?}: {text}");
        assert!(text.contains("invalid global configuration: "), "{text}");
        assert!(text.contains(why), "{config:?}: {text}");

        let out = fx.wsp(&["ls", "--json"]);
        assert!(!out.status.success(), "{config:?}");
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let error = json["error"].as_str().unwrap();
        assert!(error.contains(why), "{config:?}: {error}");
    }
}
