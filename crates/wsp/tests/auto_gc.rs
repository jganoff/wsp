//! Auto-gc is modelled on `git gc --auto`: no daemon, piggybacking on commands
//! the user already ran. Two properties make that safe, and neither held before:
//!
//! 1. It only fires from workspace-mutating commands. git triggers auto-gc from
//!    commit/merge/rebase/fetch and never from status/log/diff; wsp fired it
//!    after *every* command, so a read-only `wsp ls` could permanently delete
//!    recoverable workspaces.
//! 2. It says what it deleted. `purge` returned a count that the caller
//!    discarded, so a purge of three workspaces printed nothing at all.

use std::path::{Path, PathBuf};
use std::process::Command;

const WSP: &str = env!("CARGO_BIN_EXE_wsp");

struct Env {
    _tmp: tempfile::TempDir,
    data: PathBuf,
    ws_root: PathBuf,
}

fn make_env() -> Env {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    let ws_root = tmp.path().join("ws");
    std::fs::create_dir_all(data.join("wsp")).expect("data dir");
    std::fs::create_dir_all(&ws_root).expect("ws root");
    std::fs::write(
        data.join("wsp").join("config.yaml"),
        format!("workspaces_dir: '{}'\n", ws_root.display()),
    )
    .expect("config");
    Env {
        _tmp: tmp,
        data,
        ws_root,
    }
}

fn wsp(env: &Env, args: &[&str]) -> std::process::Output {
    let mut c = Command::new(WSP);
    c.env("XDG_DATA_HOME", &env.data)
        .env("HOME", env._tmp.path())
        .env("USERPROFILE", env._tmp.path())
        .args(args)
        .current_dir(&env.ws_root);
    c.output().expect("spawn wsp")
}

fn gc_dir(env: &Env) -> PathBuf {
    env.data.join("wsp").join("gc")
}

/// Age every gc entry past the retention window, and clear the hourly cooldown
/// so the next eligible command will actually attempt a purge.
fn make_everything_expired(env: &Env) {
    let dir = gc_dir(env);
    for item in std::fs::read_dir(&dir).expect("read gc dir") {
        let p = item.expect("entry").path();
        let meta = p.join(".wsp-gc.yaml");
        if let Ok(s) = std::fs::read_to_string(&meta) {
            let aged: String = s
                .lines()
                .map(|l| {
                    if l.starts_with("trashed_at:") {
                        "trashed_at: 2000-01-01T00:00:00Z".to_string()
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(&meta, aged).expect("write aged meta");
        }
    }
    let _ = std::fs::remove_file(dir.join(".gc-last"));
}

fn gc_entry_count(env: &Env) -> usize {
    std::fs::read_dir(gc_dir(env))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.path().is_dir())
                .count()
        })
        .unwrap_or(0)
}

fn seed_expired_entry(env: &Env, name: &str) {
    assert!(
        wsp(env, &["new", name, "--empty"]).status.success(),
        "seed: creating {name} failed"
    );
    assert!(
        wsp(env, &["rm", name, "--force", "--yes"]).status.success(),
        "seed: removing {name} failed"
    );
    make_everything_expired(env);
    assert_eq!(gc_entry_count(env), 1, "seed should leave one gc entry");
}

/// Read-only commands must not delete recoverable workspaces.
///
/// This is the regression: `wsp ls` printed "No workspaces." and destroyed a
/// recoverable workspace in the same breath.
#[test]
fn read_only_commands_do_not_purge() {
    for cmd in [
        &["ls"][..],
        &["st"][..],
        &["diff"][..],
        &["log"][..],
        // bare `wsp recover` lists, so it is read-only too
        &["recover"][..],
    ] {
        let env = make_env();
        seed_expired_entry(&env, "precious");

        let out = wsp(&env, cmd);
        let stderr = String::from_utf8_lossy(&out.stderr);

        assert_eq!(
            gc_entry_count(&env),
            1,
            "`wsp {}` purged an expired workspace; read-only commands must not \
             delete recoverable work\nstderr: {stderr}",
            cmd.join(" ")
        );
    }
}

/// A mutating command may purge — and must say so, naming what it deleted.
#[test]
fn mutating_commands_purge_and_announce() {
    let env = make_env();
    seed_expired_entry(&env, "precious");

    let out = wsp(&env, &["new", "trigger", "--empty"]);
    assert!(out.status.success(), "wsp new should succeed");
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert_eq!(
        gc_entry_count(&env),
        0,
        "a mutating command should purge the expired entry\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("gc: purged") && stderr.contains("precious"),
        "the purge must name what it deleted, or there is no record that \
         recoverable work is gone\nstderr: {stderr}"
    );
}

/// A failed purge must leave the expired workspace visible and recoverable.
///
/// Making the gc parent read-only lets recursive deletion remove the entry's
/// contents, then makes removal of the entry directory itself fail. This
/// reproduces the partial-delete state reported in issue #194.
#[test]
#[cfg(unix)]
fn purge_failure_preserves_removed_entry() {
    use std::os::unix::fs::PermissionsExt;

    let env = make_env();
    seed_expired_entry(&env, "precious");
    let dir = gc_dir(&env);
    let entry = std::fs::read_dir(&dir)
        .expect("read gc dir")
        .next()
        .expect("expired entry")
        .expect("entry")
        .path();
    let sentinel = entry.join("important.txt");
    std::fs::write(&sentinel, "preserve this data").expect("write sentinel");

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555))
        .expect("make gc parent read-only");
    let out = wsp(&env, &["new", "trigger", "--empty"]);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
        .expect("restore gc parent permissions");

    assert!(out.status.success(), "wsp new should succeed");
    assert_eq!(
        std::fs::read_to_string(&sentinel).expect("sentinel should survive failed purge"),
        "preserve this data"
    );
    assert!(
        entry.join(".wsp-gc.yaml").is_file(),
        "failed purge must preserve GC metadata"
    );
    let listed = wsp(&env, &["ls", "--removed"]);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(
        stdout.contains("precious"),
        "failed purge must leave the workspace visible to recovery; stdout: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&entry.display().to_string()),
        "purge errors must identify the failing path; stderr: {stderr}"
    );
    assert!(
        stderr.contains("Permission denied"),
        "purge errors must retain the filesystem cause; stderr: {stderr}"
    );
}

#[test]
fn batch_rm_shows_recovery_guidance_once() {
    let env = make_env();
    let names = ["cf-prep", "lifecycle", "adr0015"];
    for name in names {
        assert!(wsp(&env, &["new", name, "--empty"]).status.success());
    }

    let mut args = vec!["rm", "--force"];
    args.extend(names);
    let out = wsp(&env, &args);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(out.status.success(), "batch rm failed\nstdout: {stdout}");
    assert_eq!(
        stdout.matches("wsp recover ").count(),
        1,
        "batch output should explain recovery once, not once per workspace\nstdout: {stdout}"
    );
    assert_eq!(stdout.matches("recoverable until ").count(), names.len());
    for name in names {
        assert!(stdout.contains(&format!("Workspace \"{name}\" removed,")));
    }
}

/// Nothing expired means nothing said. The announcement is state reporting, so
/// it must be silent exactly when there is nothing to report.
#[test]
fn nothing_expired_says_nothing() {
    let env = make_env();
    assert!(wsp(&env, &["new", "keep", "--empty"]).status.success());
    assert!(
        wsp(&env, &["rm", "keep", "--force", "--yes"])
            .status
            .success()
    );
    let _ = std::fs::remove_file(gc_dir(&env).join(".gc-last"));

    let out = wsp(&env, &["new", "another", "--empty"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("gc: purged"),
        "a fresh entry is not expired, so nothing should be announced\nstderr: {stderr}"
    );
    assert_eq!(gc_entry_count(&env), 1, "the fresh entry must survive");
}

/// `gc.retention-days = 0` means keep forever, so nothing is ever purged even
/// from a mutating command.
#[test]
fn retention_zero_never_purges() {
    let env = make_env();
    std::fs::write(
        env.data.join("wsp").join("config.yaml"),
        format!(
            "workspaces_dir: '{}'\ngc_retention_days: 0\n",
            env.ws_root.display()
        ),
    )
    .expect("config");

    seed_expired_entry(&env, "forever");
    let out = wsp(&env, &["new", "trigger", "--empty"]);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert_eq!(
        gc_entry_count(&env),
        1,
        "retention 0 means keep indefinitely\nstderr: {stderr}"
    );
}

/// A retention window longer than any representable date keeps entries and
/// leaves every command that reads the deadline working.
#[test]
fn retention_beyond_the_calendar_keeps_entries() {
    let env = make_env();
    seed_expired_entry(&env, "long-lived");
    let days = u32::MAX.to_string();
    let set = wsp(&env, &["config", "set", "gc.retention-days", &days]);
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );

    for cmd in [
        &["ls"][..],
        &["ls", "--removed"][..],
        &["ls", "--removed", "--json"][..],
        &["new", "trigger", "--empty"][..],
    ] {
        let out = wsp(&env, cmd);
        assert!(
            out.status.success(),
            "`wsp {}` failed: {}",
            cmd.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let listing = wsp(&env, &["ls", "--removed"]);
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(
        listing.contains("long-lived") && listing.contains("never"),
        "the entry should be listed as never expiring: {listing}"
    );

    let doctor = wsp(&env, &["doctor", "--fix", "--json"]);
    let stdout = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        stdout.contains("gc-stale-entries"),
        "doctor should finish its gc check: {stdout} {}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert_eq!(gc_entry_count(&env), 1, "the entry must survive");
}

/// Guard the gate itself: if a command is added to the allowlist, it must be one
/// that mutates workspace state. Reading the list from the source keeps this
/// honest without duplicating it.
#[test]
fn gate_list_contains_only_mutating_commands() {
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("main.rs"),
    )
    .expect("read main.rs");
    let gate = src
        .split("command.as_str(),")
        .nth(1)
        .and_then(|s| s.split(')').next())
        .expect("could not find the gc gate in main.rs");

    for readonly in ["ls", "st", "diff", "log", "config", "doctor", "completion"] {
        assert!(
            !gate.contains(&format!("\"{readonly}\"")),
            "`{readonly}` is read-only and must not trigger auto-gc"
        );
    }
    // `recover` restores a workspace, so it belongs here. It was excluded while
    // its bare form listed, which is the ambiguity `wsp ls --removed` removed.
    for mutating in ["new", "rm", "rename", "recover"] {
        assert!(
            gate.contains(&format!("\"{mutating}\"")),
            "`{mutating}` mutates workspaces and should be able to trigger auto-gc"
        );
    }
}
