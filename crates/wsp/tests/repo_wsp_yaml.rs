//! A clone's `.wsp.yaml` that wsp cannot parse is reported and left alone.
//! These run the real binary, because the read and the write that would replace
//! the file meet only in the commands.
use std::fs;
use std::path::PathBuf;

use assert_cmd::Command;

const IDENTITY: &str = "test.local/acme/app";
/// Valid YAML whose `repos` is not the list a template needs.
const UNPARSABLE: &str = "repos: {x: 1}\nsetup_commands: [keepme]\n";
const CAUSE: &str = "repos: invalid type: map, expected a sequence";

struct Fixture {
    tmp: tempfile::TempDir,
    clone: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data/wsp");
        let ws = tmp.path().join("workspaces/demo");
        let clone = ws.join("app");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&clone).unwrap();
        fs::write(
            data_dir.join("config.yaml"),
            format!(
                "repos:\n  {IDENTITY}:\n    url: git@test.local:acme/app.git\n    \
                 added: 2024-01-01T00:00:00Z\n"
            ),
        )
        .unwrap();
        fs::write(
            ws.join(".wsp.yaml"),
            format!(
                "name: demo\nbranch: demo\ncreated: 2024-01-01T00:00:00Z\n\
                 repos:\n  {IDENTITY}:\n"
            ),
        )
        .unwrap();
        Self { tmp, clone }
    }

    fn wsp_yaml(&self) -> PathBuf {
        self.clone.join(".wsp.yaml")
    }

    fn setup_commands(&self, args: &[&str]) -> std::process::Output {
        Command::cargo_bin("wsp")
            .unwrap()
            .current_dir(&self.clone)
            .env("XDG_DATA_HOME", self.tmp.path().join("data"))
            .env("NO_COLOR", "1")
            .args(["repo", "setup-commands"])
            .args(args)
            .output()
            .unwrap()
    }
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn an_unparsable_file_is_reported_and_left_unchanged() {
    for args in [
        &["add", "--repo", "--", "new"][..],
        &["rm", "--repo", "--", "keepme"],
        &["clear", "--repo", "--yes"],
        &["ls"],
    ] {
        let fx = Fixture::new();
        fs::write(fx.wsp_yaml(), UNPARSABLE).unwrap();

        let out = fx.setup_commands(args);

        let text = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {text}");
        assert!(
            text.contains("could not parse") && text.contains(".wsp.yaml") && text.contains(CAUSE),
            "{args:?}: {text}"
        );
        assert_eq!(
            fs::read_to_string(fx.wsp_yaml()).unwrap(),
            UNPARSABLE,
            "{args:?} rewrote the file"
        );
    }
}

#[test]
fn ls_json_reports_an_unparsable_file() {
    let fx = Fixture::new();
    fs::write(fx.wsp_yaml(), UNPARSABLE).unwrap();

    let out = fx.setup_commands(&["ls", "--json"]);

    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let error = json["error"].as_str().unwrap();
    assert!(error.contains(CAUSE), "{error}");
}

#[test]
fn a_missing_file_has_no_commands_and_add_creates_it() {
    let fx = Fixture::new();

    let out = fx.setup_commands(&["ls"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = fx.setup_commands(&["add", "--repo", "--", "new"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(fx.wsp_yaml()).unwrap(),
        "setup_commands:\n- new\n"
    );
}

/// `init` reads the same file and prompts for replacements, so it needs a
/// terminal to get as far as the write.
#[cfg(unix)]
#[test]
fn init_reports_an_unparsable_file_and_leaves_it_unchanged() {
    use std::io::{Read as _, Write as _};

    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let fx = Fixture::new();
    fs::write(fx.wsp_yaml(), UNPARSABLE).unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(&fx.clone)
        .status()
        .unwrap();
    assert!(git.success());

    let pair = native_pty_system().openpty(PtySize::default()).unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_wsp"));
    command.arg("init");
    command.cwd(&fx.clone);
    command.env("XDG_DATA_HOME", fx.tmp.path().join("data"));
    command.env("NO_COLOR", "1");
    let mut reader = pair.master.try_clone_reader().unwrap();
    // One command and the blank line that ends the list, for an `init` that
    // reaches its prompt.
    let mut writer = pair.master.take_writer().unwrap();
    writer.write_all(b"new\n\n").unwrap();
    let mut child = pair.slave.spawn_command(command).unwrap();
    // The slave must close here or the master never sees end-of-file.
    drop(pair.slave);
    let mut output = Vec::new();
    // Linux reports a closed slave as EIO, which ends the stream.
    let _ = reader.read_to_end(&mut output);
    let status = child.wait().unwrap();

    let text = String::from_utf8_lossy(&output);
    assert_eq!(status.exit_code(), 1, "{text}");
    assert!(text.contains(CAUSE), "{text}");
    assert_eq!(
        fs::read_to_string(fx.wsp_yaml()).unwrap(),
        UNPARSABLE,
        "init rewrote the file"
    );
}
