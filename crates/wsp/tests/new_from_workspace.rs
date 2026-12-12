//! `wsp new` run inside a workspace copies that workspace's repo list. The copy
//! is not a template the user chose, so it must neither print the template
//! agent-instructions warning nor seed the new workspace's `AGENTS.md` with the
//! source workspace's heading.
//!
//! Unix only: the fixture drives a git daemon and a workspace tree laid out
//! under a fake `HOME`, which the Windows runners resolve differently.

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

const WSP: &str = env!("CARGO_BIN_EXE_wsp");
const AGENT_WARNING: &str = "this template includes agent instructions";

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Serve one bare repository, `acme/widgets`, over a local Git daemon so its
/// URL is a valid wsp identity without any network service.
fn serve_remote(root: &Path) -> (std::process::Child, String) {
    let bare = root.join("acme/widgets.git");
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    wsp_core::testutil::setup_bare_repo(&bare);
    let source = tempfile::tempdir().unwrap();
    git(source.path(), &["init", "--initial-branch=main"]);
    wsp_core::testutil::local_commit(source.path(), "README.md", "widgets");
    git(
        source.path(),
        &["remote", "add", "origin", bare.to_str().unwrap()],
    );
    git(source.path(), &["push", "origin", "main"]);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut child = Command::new("git")
        .args([
            "daemon",
            "--reuseaddr",
            "--export-all",
            &format!("--base-path={}", root.display()),
            "--listen=127.0.0.1",
            &format!("--port={port}"),
            root.to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let address = format!("127.0.0.1:{port}").parse().unwrap();
    for _ in 0..50 {
        if std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(20))
            .is_ok()
        {
            return (child, format!("git://127.0.0.1:{port}/acme/widgets.git"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("git daemon did not start on port {port}");
}

fn wsp(root: &Path, cwd: &Path, args: &[&str]) -> Output {
    Command::new(WSP)
        .args(args)
        .current_dir(cwd)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env_remove("WSP_PWD")
        .env_remove("WSP_SHELL")
        .output()
        .unwrap()
}

fn succeeds(output: &Output) -> String {
    assert!(
        output.status.success(),
        "wsp failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A source workspace holding `acme/widgets`, plus the directory to run `wsp`
/// from to start a second workspace out of it.
fn source_workspace(root: &Path) -> (std::process::Child, std::path::PathBuf) {
    let (daemon, url) = serve_remote(&root.join("remotes"));
    std::fs::create_dir_all(root.join("home")).unwrap();
    wsp_core::config::Config::default()
        .save_to(&root.join("data/wsp/config.yaml"))
        .unwrap();
    succeeds(&wsp(root, root, &["new", "refund-flow", "--empty"]));
    let source = root.join("home/dev/workspaces/refund-flow");
    succeeds(&wsp(root, &source, &["repo", "add", &url]));
    assert!(source.join("AGENTS.md").exists());
    (daemon, source)
}

fn heading(root: &Path, workspace: &str) -> String {
    let agents = std::fs::read_to_string(
        root.join("home/dev/workspaces")
            .join(workspace)
            .join("AGENTS.md"),
    )
    .unwrap();
    agents.lines().next().unwrap().to_string()
}

#[test]
fn a_workspace_started_from_inside_another_names_itself_in_agents_md() {
    let temp = tempfile::tempdir().unwrap();
    let (mut daemon, source) = source_workspace(temp.path());

    let stderr = succeeds(&wsp(temp.path(), &source, &["new", "fix-retry"]));
    let _ = daemon.kill();
    let _ = daemon.wait();

    assert!(
        stderr.contains("Copying 1 repo from workspace refund-flow"),
        "the implicit copy should run: {stderr}"
    );
    assert!(
        !stderr.contains(AGENT_WARNING),
        "no template was chosen, so no template warning: {stderr}"
    );
    assert_eq!(heading(temp.path(), "fix-retry"), "# Workspace: fix-retry");
}

#[test]
fn an_explicit_source_workspace_names_the_new_one_in_agents_md() {
    let temp = tempfile::tempdir().unwrap();
    let (mut daemon, _source) = source_workspace(temp.path());

    let stderr = succeeds(&wsp(
        temp.path(),
        temp.path(),
        &["new", "fix-retry", "-w", "refund-flow"],
    ));
    let _ = daemon.kill();
    let _ = daemon.wait();

    assert!(!stderr.contains(AGENT_WARNING), "{stderr}");
    assert_eq!(heading(temp.path(), "fix-retry"), "# Workspace: fix-retry");
}
