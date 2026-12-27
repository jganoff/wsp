//! `wsp template agent-md set` applies its 1 MiB cap while reading.
//!
//! A source that never ends (`/dev/zero`, stdin from `/dev/zero`, a FIFO with
//! no writer) must not hang the command. These tests run the real binary: a
//! hang is a timeout, not a missing error string.

use std::fs::File;
use std::io::Write;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use wsp_core::testutil::local_commit;

const WSP: &str = env!("CARGO_BIN_EXE_wsp");
const LIMIT: usize = 1_048_576;

struct Env {
    _tmp: tempfile::TempDir,
    data: PathBuf,
    home: PathBuf,
    gitconfig: PathBuf,
    scratch: PathBuf,
}

fn make_env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let home = tmp.path().join("home");
    let workspaces = tmp.path().join("workspaces");
    let source = tmp.path().join("source");
    let scratch = tmp.path().join("scratch");
    for dir in [&data, &home, &workspaces, &source, &scratch] {
        std::fs::create_dir_all(dir).unwrap();
    }

    let gitconfig = tmp.path().join("gitconfig");
    std::fs::write(
        &gitconfig,
        "[user]\n\temail = fuzz@test.local\n\tname = Agent Md\n[commit]\n\tgpgsign = false\n",
    )
    .unwrap();

    Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(&source)
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    local_commit(&source, "README.md", "fixture");

    let env = Env {
        _tmp: tmp,
        data,
        home,
        gitconfig,
        scratch,
    };
    run_ok(
        &env,
        &[
            "config",
            "set",
            "workspaces-dir",
            workspaces.to_str().unwrap(),
            "--global",
        ],
    );
    run_ok(&env, &["registry", "add", source.to_str().unwrap()]);
    run_ok(&env, &["template", "new", "tpl", source.to_str().unwrap()]);
    env
}

fn wsp(env: &Env) -> Command {
    let mut cmd = Command::new(WSP);
    cmd.env("XDG_DATA_HOME", &env.data)
        .env("HOME", &env.home)
        .env("USERPROFILE", &env.home)
        .env("GIT_CONFIG_GLOBAL", &env.gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(&env.scratch);
    cmd
}

fn run_ok(env: &Env, args: &[&str]) {
    let out = wsp(env).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "setup `wsp {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn wait_with_timeout(mut child: std::process::Child, limit: Duration) -> (Option<i32>, String) {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(mut err) = child.stderr.take() {
                use std::io::Read;
                let _ = err.read_to_string(&mut stderr);
            }
            return (status.code(), stderr);
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "wsp template agent-md set did not exit within {:?}; the read is unbounded",
                limit
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn run_agent_md_set(env: &Env, path: &str, stdin: Option<File>) -> (Option<i32>, String) {
    let mut cmd = wsp(env);
    cmd.args(["template", "agent-md", "set", "tpl", path])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(file) = stdin {
        cmd.stdin(file);
    } else {
        cmd.stdin(Stdio::null());
    }
    wait_with_timeout(cmd.spawn().unwrap(), Duration::from_secs(3))
}

#[test]
fn oversized_regular_file_is_rejected() {
    let env = make_env();
    let path = env.scratch.join("big.md");
    std::fs::write(&path, vec![b'x'; LIMIT + 1]).unwrap();
    let (code, stderr) = run_agent_md_set(&env, path.to_str().unwrap(), None);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("exceeds 1 MiB limit"),
        "expected the size cap, got: {stderr}"
    );
}

#[test]
fn regular_file_within_limit_is_accepted() {
    let env = make_env();
    let path = env.scratch.join("notes.md");
    std::fs::write(&path, "# notes\n").unwrap();
    let (code, stderr) = run_agent_md_set(&env, path.to_str().unwrap(), None);
    assert_eq!(code, Some(0), "{stderr}");
    let shown = wsp(&env)
        .args(["template", "export", "tpl", "--stdout"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&shown.stdout);
    assert!(
        stdout.contains("# notes"),
        "template should keep the agent-md content, got: {stdout}"
    );
}

#[cfg(unix)]
#[test]
fn dev_zero_is_rejected_without_hanging() {
    let env = make_env();
    let (code, stderr) = run_agent_md_set(&env, "/dev/zero", None);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("not a regular file") || stderr.contains("exceeds 1 MiB limit"),
        "expected a bounded rejection, got: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn stdin_from_dev_zero_is_rejected_without_hanging() {
    let env = make_env();
    let zero = File::open("/dev/zero").unwrap();
    let (code, stderr) = run_agent_md_set(&env, "-", Some(zero));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("exceeds 1 MiB limit"),
        "expected the size cap on stdin, got: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn fifo_without_a_writer_is_rejected_without_hanging() {
    let env = make_env();
    let fifo = env.scratch.join("agent.fifo");
    make_fifo(&fifo);
    let (code, stderr) = run_agent_md_set(&env, fifo.to_str().unwrap(), None);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("not a regular file"),
        "expected a regular-file check, got: {stderr}"
    );
}

#[cfg(unix)]
fn make_fifo(path: &Path) {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success(), "mkfifo {}", path.display());
}

#[test]
fn stdin_larger_than_limit_is_rejected() {
    let env = make_env();
    let path = env.scratch.join("stdin.md");
    {
        let mut file = File::create(&path).unwrap();
        file.write_all(&vec![b'y'; LIMIT + 8]).unwrap();
    }
    let input = File::open(&path).unwrap();
    let (code, stderr) = run_agent_md_set(&env, "-", Some(input));
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("exceeds 1 MiB limit"),
        "expected the size cap on stdin, got: {stderr}"
    );
}
