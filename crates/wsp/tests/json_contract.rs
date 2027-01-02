//! `--json` is a contract: every command answers with exactly one JSON value on
//! stdout, an object with an `error` string when it fails, and nothing JSON on
//! stderr.
//!
//! Each non-hidden leaf command needs a row in `table.rs` (a success invocation
//! and an error invocation) or an `EXEMPT` entry with a reason. A unit test in
//! `cli/mod.rs` compares that table with the clap tree in both directions, so a
//! new command without a row fails there; this file runs every row.
//!
//! Every output, success and error, must also validate against the schema the
//! same binary prints for `wsp <command> --schema`, so the schema describes
//! what the command really prints.
//!
//! Rows run in order against one sandbox: a registered repo, a few empty
//! workspaces, and a git config that maps the test remote onto a local
//! repository. Nothing touches the network. Later rows may rely on what earlier
//! rows left behind (`rm` runs before `recover`), which is why this is a single
//! test and not one per row.
//!
//! Nothing here is platform specific: argv-only fixtures, local git repos and
//! `file://` URLs built with `url::Url`, so it runs on Linux, macOS and Windows.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use wsp_core::testutil::local_commit;

#[path = "json_contract/table.rs"]
mod table;

use table::{In, MAIN, MOVED_REMOTE, Neutral, OTHER_REMOTE, REMOTE, ROWS};

const WSP: &str = env!("CARGO_BIN_EXE_wsp");

/// Everything an invocation can leave behind that a row may depend on.
struct World {
    root: tempfile::TempDir,
    data: PathBuf,
    workspaces: PathBuf,
    gitconfig: PathBuf,
    scratch: PathBuf,
}

impl World {
    fn new() -> World {
        let root = tempfile::tempdir().unwrap();
        // Windows canonicalization yields a verbatim `\\?\` path, which git cannot
        // extend with `/`; the plain form names the same directory.
        let canonical = root.path().canonicalize().unwrap();
        let base = PathBuf::from(
            canonical
                .to_string_lossy()
                .strip_prefix(r"\\?\")
                .unwrap_or(&canonical.to_string_lossy()),
        );
        let source = base.join("source");
        let data = base.join("data");
        let workspaces = base.join("workspaces");
        let scratch = base.join("scratch");
        let home = base.join("home");
        for dir in [&source, &workspaces, &scratch, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        git(&source, &["init", "--initial-branch=main"]);
        local_commit(&source, "README.md", "fixture");

        let source_url = url::Url::from_file_path(&source).unwrap();
        let gitconfig = base.join("gitconfig");
        std::fs::write(
            &gitconfig,
            format!(
                "[user]\n\temail = json@test.local\n\tname = Json Contract\n\
                 [commit]\n\tgpgsign = false\n\
                 [url \"{source_url}\"]\n\tinsteadOf = {REMOTE}\n\tinsteadOf = {OTHER_REMOTE}\n\
                 \tinsteadOf = {MOVED_REMOTE}\n"
            ),
        )
        .unwrap();
        std::fs::write(scratch.join("agent.md"), "# agent notes\n").unwrap();

        let world = World {
            root,
            data,
            workspaces,
            gitconfig,
            scratch,
        };
        world.setup();
        world
    }

    fn command(&self, cwd: &Path, args: &[String]) -> Command {
        let mut command = Command::new(WSP);
        command
            .args(args)
            .current_dir(cwd)
            .env("XDG_DATA_HOME", &self.data)
            .env("HOME", self.root.path().join("home"))
            .env("USERPROFILE", self.root.path().join("home"))
            .env("GIT_CONFIG_GLOBAL", &self.gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("NO_COLOR", "1")
            .env_remove("WSP_SHELL")
            .env_remove("WSP_CD_FILE");
        command
    }

    fn cwd(&self, place: In) -> PathBuf {
        match place {
            In::Neutral => self.scratch.clone(),
            In::Workspace(name) => self.workspaces.join(name),
        }
    }

    /// Run a fixture step, which must succeed.
    fn step(&self, place: In, args: &[&str]) {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let output = self.command(&self.cwd(place), &args).output().unwrap();
        assert!(
            output.status.success(),
            "fixture step wsp {args:?} failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn setup(&self) {
        let workspaces = self.workspaces.display().to_string();
        self.step(
            Neutral,
            &["config", "set", "workspaces-dir", &workspaces, "--global"],
        );
        self.step(Neutral, &["registry", "add", REMOTE]);
        for name in [MAIN, "movable", "doomed"] {
            self.step(Neutral, &["new", name, "--empty"]);
        }
        // `template import` and `template export` read and write these.
        std::fs::write(
            self.scratch.join("import.yaml"),
            format!("repos:\n  - url: {REMOTE}\n"),
        )
        .unwrap();
    }

    fn run(&self, place: In, argv: &[&str]) -> Output {
        let dir = self.scratch.display().to_string();
        // First, so a trailing `-- <command>` cannot swallow it.
        let mut args = vec!["--json".to_string()];
        args.extend(argv.iter().map(|a| a.replace("{dir}", &dir)));
        self.command(&self.cwd(place), &args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }
}

/// `wsp <path> --schema`, made strict: an object may hold only the properties
/// its schema declares. The published schema leaves objects open, so a
/// consumer keeps working when a later wsp adds a field. Here a field the
/// schema does not know about is a schema that has drifted from the output.
fn strict_schema(world: &World, path: &str) -> Result<jsonschema::Validator, String> {
    let mut argv: Vec<String> = path.split(' ').map(String::from).collect();
    argv.push("--schema".into());
    let output = world
        .command(&world.cwd(Neutral), &argv)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    if !output.status.success() {
        return Err(format!(
            "`wsp {path} --schema` failed: {}",
            describe(&output)
        ));
    }
    let mut schema = one_json_value(&output)?;
    close_objects(&mut schema);
    jsonschema::validator_for(&schema).map_err(|e| format!("`wsp {path} --schema`: {e}"))
}

fn close_objects(schema: &mut serde_json::Value) {
    match schema {
        serde_json::Value::Object(object) => {
            if object.contains_key("properties") {
                object
                    .entry("additionalProperties")
                    .or_insert(serde_json::Value::Bool(false));
            }
            object.values_mut().for_each(close_objects);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(close_objects),
        _ => {}
    }
}

fn check_schema(validator: &jsonschema::Validator, output: &Output) -> Result<(), String> {
    let value = one_json_value(output)?;
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "does not match its --schema:\n  {}\n{value:#}",
            errors.join("\n  ")
        ))
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Stdout must hold exactly one JSON value and nothing else.
fn one_json_value(output: &Output) -> Result<serde_json::Value, String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut values = serde_json::Deserializer::from_str(&stdout).into_iter::<serde_json::Value>();
    let first = match values.next() {
        Some(Ok(value)) => value,
        other => return Err(format!("stdout is not a JSON value ({other:?}):\n{stdout}")),
    };
    if values.next().is_some() {
        return Err(format!("stdout holds more than one JSON value:\n{stdout}"));
    }
    Ok(first)
}

/// Stderr may carry progress and hints, but never a JSON document: a consumer
/// that merges the streams must still find one value.
fn stderr_has_no_json(output: &Output) -> Result<(), String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut values = serde_json::Deserializer::from_str(&stderr).into_iter::<serde_json::Value>();
    if let Some(Ok(value)) = values.next() {
        return Err(format!("stderr starts with a JSON document: {value}"));
    }
    for line in stderr.lines().map(str::trim_start) {
        if (line.starts_with('{') || line.starts_with('['))
            && serde_json::from_str::<serde_json::Value>(line).is_ok()
        {
            return Err(format!("stderr carries a JSON document: {line}"));
        }
    }
    Ok(())
}

fn describe(output: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn check_success(output: &Output) -> Result<(), String> {
    if !output.status.success() {
        return Err(format!("expected exit 0: {}", describe(output)));
    }
    let value = one_json_value(output)?;
    if !value.is_object() || value.get("error").is_some() {
        return Err(format!("a success is an object without `error`: {value}"));
    }
    stderr_has_no_json(output)
}

fn check_error(output: &Output) -> Result<(), String> {
    if output.status.success() {
        return Err(format!("expected a non-zero exit: {}", describe(output)));
    }
    let value = one_json_value(output)?;
    if !value.get("error").is_some_and(|e| e.is_string()) {
        return Err(format!(
            "an error is an object with a string `error`: {value}"
        ));
    }
    stderr_has_no_json(output)
}

#[test]
fn every_command_answers_in_json() {
    let world = World::new();
    let mut failures = Vec::new();
    for row in ROWS {
        let schema = strict_schema(&world, row.path);
        if let Err(why) = &schema {
            failures.push(format!("{} schema: {why}", row.path));
        }
        let matches_schema = |output: &Output| match &schema {
            Ok(validator) => check_schema(validator, output),
            Err(_) => Ok(()),
        };
        for step in row.before {
            let step = world.run(row.ok_in, step);
            if let Err(why) = check_success(&step).and_then(|()| matches_schema(&step)) {
                failures.push(format!("{} fixture step failed: {why}", row.path));
            }
        }
        let ok = world.run(row.ok_in, row.ok);
        if let Err(why) = check_success(&ok).and_then(|()| matches_schema(&ok)) {
            failures.push(format!(
                "{} success `wsp {}`: {why}",
                row.path,
                row.ok.join(" ")
            ));
        }
        let bad = world.run(row.err_in, row.err);
        if let Err(why) = check_error(&bad).and_then(|()| matches_schema(&bad)) {
            failures.push(format!(
                "{} error `wsp {}`: {why}",
                row.path,
                row.err.join(" ")
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} invocations broke the --json contract:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

/// Clap rejects these before any command runs, which is a different path from a
/// runtime error: the exit status stays clap's (2) and the message is the same
/// shape.
#[test]
fn usage_errors_are_json_with_exit_code_two() {
    let world = World::new();
    let cases: &[(&[&str], &str)] = &[
        (&["no-such-command"], "unrecognized subcommand"),
        (&["ls", "--no-such-flag"], "unexpected argument"),
        (&["template", "show"], "required arguments"),
        (&["--git-progress", "bogus", "ls"], "invalid value"),
        (&["ls", "--quiet"], "cannot be used with '--json'"),
        (&["list", "-q"], "cannot be used with '--json'"),
    ];
    for (argv, expected) in cases {
        for json_first in [false, true] {
            let mut args: Vec<&str> = argv.to_vec();
            if json_first {
                args.insert(0, "--json");
            }
            let output = if json_first {
                let owned: Vec<String> = args.iter().map(|a| a.to_string()).collect();
                world
                    .command(&world.cwd(Neutral), &owned)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .unwrap()
            } else {
                world.run(Neutral, &args)
            };
            let label = format!("usage error wsp {args:?} (--json first: {json_first})");
            assert_eq!(output.status.code(), Some(2), "{label}");
            let value = one_json_value(&output).unwrap_or_else(|why| panic!("{label}: {why}"));
            let message = value["error"].as_str().unwrap_or_else(|| {
                panic!("{label}: no string `error`: {value}");
            });
            assert!(message.contains(expected), "{label}: {message}");
            assert!(
                output.stderr.is_empty(),
                "{label}: stderr must be clean: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

/// `--help` and `--version` are answers, not errors: they keep their text and
/// exit 0 even with `--json`.
#[test]
fn help_and_version_keep_their_text_under_json() {
    let world = World::new();
    for argv in [["--json", "--help"], ["--json", "--version"]] {
        let owned: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        let output = world.command(&world.cwd(Neutral), &owned).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{argv:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            serde_json::from_str::<serde_json::Value>(&stdout).is_err(),
            "{argv:?} printed JSON: {stdout}"
        );
        assert!(stdout.contains("wsp"), "{argv:?}: {stdout}");
    }
}
