//! `wsp registry add` of a local path fails with one clear message and leaves
//! the data directory untouched.
//!
//! Runs the real binary: the message is what a user sees, and "nothing was
//! written" can only be checked against a real filesystem.

use std::path::Path;
use std::process::Command;

const WSP: &str = env!("CARGO_BIN_EXE_wsp");

fn entries(dir: &Path) -> Vec<String> {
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
fn registry_add_local_path_is_refused_and_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let bare = tmp.path().join("demo.git");
    std::fs::create_dir_all(&bare).unwrap();

    let abs = bare.display().to_string();
    let file_url = format!("file://{abs}");
    let inputs = [
        abs.as_str(),
        "./demo.git",
        "../demo.git",
        "~/demo.git",
        file_url.as_str(),
        "file://localhost/srv/demo.git",
    ];
    for input in inputs {
        let out = Command::new(WSP)
            .args(["registry", "add", input])
            .env("XDG_DATA_HOME", &data)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{input}: should fail");
        assert!(
            stderr.contains("local paths are not supported"),
            "{input}: {stderr}"
        );
        assert!(stderr.contains("insteadOf"), "{input}: {stderr}");
        assert!(
            !stderr.contains("relative URL without a base")
                && !stderr.contains("host cannot be empty"),
            "{input}: raw parser error leaked: {stderr}"
        );
    }
    assert_eq!(entries(&data), Vec::<String>::new(), "data dir was written");
    assert_eq!(entries(&home), Vec::<String>::new(), "HOME was written");
}
