//! The one-time upgrade notice obeys the same switches as every other hint.

use std::process::Command;

/// Runs `wsp config ls` as if the last run was an older version, and returns
/// stderr.
fn first_run_after_upgrade(config: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("wsp");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("last-version"), "0.0.1").unwrap();
    std::fs::write(
        data.join("config.yaml"),
        format!("branch_prefix: t\n{config}"),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_wsp"))
        .args(["config", "ls"])
        .current_dir(tmp.path())
        .env("XDG_DATA_HOME", tmp.path())
        .env("HOME", tmp.path())
        .env("USERPROFILE", tmp.path())
        .env_remove("WSP_PWD")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{stderr}");
    stderr
}

#[test]
fn hints_and_advice_switches_silence_the_upgrade_notice() {
    for (config, shown) in [
        ("", true),
        ("hints: true\n", true),
        ("advice:\n  branchPrefix: false\n", true),
        ("hints: false\n", false),
        ("advice:\n  whatsnew: false\n", false),
    ] {
        let stderr = first_run_after_upgrade(config);
        assert_eq!(
            stderr.contains("wsp upgraded from v0.0.1"),
            shown,
            "config {config:?}: {stderr}"
        );
    }
}
