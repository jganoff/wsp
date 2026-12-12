//! Interactive progress under a real pseudo-terminal.
//!
//! The binary runs on the slave side of a PTY, so `stderr` is a terminal and
//! the renderer takes its in-place path. The test reads the raw master side.
//!
//! Git reaches each fixture upstream through an ssh transport that the test
//! controls. The transport reports that it has started over a FIFO, blocks
//! until the test writes to a second FIFO, then runs the real
//! `git upload-pack` on a local bare repository. Ordering comes from those
//! signals and from the bytes the terminal receives. Timeouts are watchdogs.
//!
//! Windows is excluded: the transport is a POSIX shell script and ConPTY
//! re-renders output rather than relaying the raw bytes asserted here.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const WSP: &str = env!("CARGO_BIN_EXE_wsp");
/// The documented reveal delay, spelled out so a changed constant fails here.
const REVEAL_DELAY: Duration = Duration::from_millis(500);
const WATCHDOG: Duration = Duration::from_secs(60);
const HIDE: &[u8] = b"\x1b[?25l";
const SHOW: &[u8] = b"\x1b[?25h";
const ERASE_LINE: &[u8] = b"\x1b[2K";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    count(haystack, needle) > 0
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rposition(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

/// Whether the bytes contain an ESC, a C1 control or a carriage return.
fn has_terminal_control(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.chars()
        .any(|c| c == '\x1b' || c == '\r' || ('\u{80}'..='\u{9f}').contains(&c))
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn mkfifo(path: &Path) -> std::fs::File {
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
    // Read-write keeps the FIFO open for the test's lifetime, so the
    // transport's opens never block and its reads never see end-of-file.
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
}

/// The transport reports each start by repository name, then waits for a
/// release line.
struct Gate {
    entered: Receiver<String>,
    release: std::fs::File,
}

impl Gate {
    fn wait_entered(&self, count: usize) -> Vec<String> {
        let mut names = Vec::new();
        while names.len() < count {
            match self.entered.recv_timeout(WATCHDOG) {
                Ok(name) => names.push(name),
                Err(error) => panic!("transport never started ({error}); saw {names:?}"),
            }
        }
        names.sort();
        names
    }

    fn release(&mut self) {
        // One line per blocked transport; surplus lines are harmless.
        self.release.write_all(&b"go\n".repeat(16)).unwrap();
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    gate: Option<Gate>,
}

const SSH_TRANSPORT: &str = r#"#!/bin/sh
for command; do :; done
repo=${command##*/}
repo=${repo%\'}
if [ -n "$WSP_TEST_GATE" ]; then
  echo "$repo" > "$WSP_TEST_ENTERED"
  IFS= read -r _ < "$WSP_TEST_RELEASE"
fi
exec git upload-pack "$WSP_TEST_UPSTREAMS/$repo"
"#;

impl Fixture {
    /// Registers `repos` from local upstreams and creates the given
    /// workspaces, each listing the repositories it contains.
    fn new(repos: &[&str], workspaces: &[(&str, &[&str])]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let upstreams = root.join("upstreams");
        std::fs::create_dir_all(root.join("data/wsp")).unwrap();
        let transport = root.join("ssh-transport");
        std::fs::write(&transport, SSH_TRANSPORT).unwrap();
        std::fs::set_permissions(&transport, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            root.join("gitconfig"),
            format!(
                "[core]\n\tsshCommand = {}\n[ssh]\n\tvariant = ssh\n\
                 [user]\n\temail = fixture@example.test\n\tname = Fixture\n\
                 [commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n",
                transport.display()
            ),
        )
        .unwrap();
        wsp_core::config::Config {
            workspaces_dir: Some(root.join("workspaces").display().to_string()),
            hints: Some(false),
            ..Default::default()
        }
        .save_to(&root.join("data/wsp/config.yaml"))
        .unwrap();

        let fixture = Self {
            _tmp: tmp,
            root,
            gate: None,
        };
        for repo in repos {
            let source = fixture.root.join("source").join(repo);
            std::fs::create_dir_all(&source).unwrap();
            git(&source, &["init", "--quiet", "--initial-branch=main"]);
            git(&source, &["config", "user.email", "fixture@example.test"]);
            git(&source, &["config", "user.name", "Fixture"]);
            git(&source, &["config", "commit.gpgsign", "false"]);
            git(
                &source,
                &["commit", "--quiet", "--allow-empty", "-m", "initial"],
            );
            std::fs::create_dir_all(&upstreams).unwrap();
            git(
                &fixture.root,
                &[
                    "clone",
                    "--quiet",
                    "--bare",
                    source.to_str().unwrap(),
                    upstreams.join(format!("{repo}.git")).to_str().unwrap(),
                ],
            );
            fixture.setup(&fixture.root, &["registry", "add", &url(repo)]);
        }
        for (name, members) in workspaces {
            let mut args = vec!["new", *name];
            args.extend(members.iter().copied());
            fixture.setup(&fixture.root, &args);
        }
        // Give every fetch something to transfer.
        for repo in repos {
            let source = fixture.root.join("source").join(repo);
            git(
                &source,
                &["commit", "--quiet", "--allow-empty", "-m", "advance"],
            );
            git(
                &source,
                &[
                    "push",
                    "--quiet",
                    upstreams.join(format!("{repo}.git")).to_str().unwrap(),
                    "HEAD:refs/heads/main",
                ],
            );
        }
        fixture
    }

    /// Environment shared by every invocation. The system gitconfig is
    /// excluded so host URL rewrites cannot redirect the fixture transport.
    fn env(&self) -> Vec<(&'static str, String)> {
        let path = std::env::var("PATH").unwrap_or_default();
        vec![
            ("PATH", path),
            ("HOME", self.root.display().to_string()),
            (
                "XDG_DATA_HOME",
                self.root.join("data").display().to_string(),
            ),
            (
                "GIT_CONFIG_GLOBAL",
                self.root.join("gitconfig").display().to_string(),
            ),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_TERMINAL_PROMPT", "0".into()),
            ("TERM", "xterm-256color".into()),
            (
                "WSP_TEST_UPSTREAMS",
                self.root.join("upstreams").display().to_string(),
            ),
        ]
    }

    fn setup(&self, dir: &Path, args: &[&str]) {
        let mut command = Command::new(WSP);
        command.args(args).current_dir(dir).env_clear();
        command.envs(self.env());
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "fixture {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Blocks every transport started from now on until `Gate::release`.
    fn arm_gate(&mut self) -> Vec<(&'static str, String)> {
        let entered = self.root.join("entered");
        let release = self.root.join("release");
        let entered_fifo = mkfifo(&entered);
        let release_fifo = mkfifo(&release);
        let (send, receive) = mpsc::channel();
        let reader = entered_fifo.try_clone().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let line = line.unwrap();
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        // `entered_fifo` stays open through the reader's clone; the sender's
        // opens must never block.
        std::mem::forget(entered_fifo);
        self.gate = Some(Gate {
            entered: receive,
            release: release_fifo,
        });
        vec![
            ("WSP_TEST_GATE", "1".into()),
            ("WSP_TEST_ENTERED", entered.display().to_string()),
            ("WSP_TEST_RELEASE", release.display().to_string()),
        ]
    }

    fn gate(&mut self) -> &mut Gate {
        self.gate.as_mut().expect("gate armed")
    }
}

fn url(repo: &str) -> String {
    format!("git@test.local:user/{repo}.git")
}

/// A running `wsp` on a PTY, with its raw output timestamped as it arrives.
struct Pty {
    chunks: Receiver<(Instant, Vec<u8>)>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    started: Instant,
    bytes: Vec<u8>,
    /// When each prefix length of `bytes` was complete.
    arrivals: Vec<(Instant, usize)>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Pty {
    fn spawn(
        fixture: &Fixture,
        extra: Vec<(&'static str, String)>,
        dir: &Path,
        args: &[&str],
    ) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new(WSP);
        command.args(args);
        command.cwd(dir);
        command.env_clear();
        for (key, value) in fixture.env().into_iter().chain(extra) {
            command.env(key, value);
        }
        let started = Instant::now();
        let child = pair.slave.spawn_command(command).unwrap();
        // The slave must close here or the master never sees end-of-file.
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let (send, chunks) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            // Linux reports a closed slave as EIO, which ends the stream.
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0
                    || send
                        .send((Instant::now(), buffer[..count].to_vec()))
                        .is_err()
                {
                    break;
                }
            }
        });
        Self {
            chunks,
            child,
            started,
            bytes: Vec::new(),
            arrivals: Vec::new(),
            _master: pair.master,
        }
    }

    /// Reads until `done` holds for everything received so far.
    fn read_until(&mut self, what: &str, done: impl Fn(&[u8]) -> bool) {
        let deadline = Instant::now() + WATCHDOG;
        while !done(&self.bytes) {
            match self
                .chunks
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok((at, chunk)) => {
                    self.bytes.extend(chunk);
                    self.arrivals.push((at, self.bytes.len()));
                }
                Err(RecvTimeoutError::Timeout) => {
                    panic!("timed out waiting for {what}:\n{}", self.show())
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("output ended before {what}:\n{}", self.show())
                }
            }
        }
    }

    /// When the byte at `offset` had arrived, as time since spawn.
    fn arrival(&self, offset: usize) -> Duration {
        let (at, _) = self
            .arrivals
            .iter()
            .find(|(_, length)| *length > offset)
            .expect("offset was received");
        at.duration_since(self.started)
    }

    /// Drains to end-of-file and returns the whole transcript and exit code.
    fn finish(mut self) -> (Vec<u8>, u32) {
        let deadline = Instant::now() + WATCHDOG;
        loop {
            match self
                .chunks
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok((_, chunk)) => self.bytes.extend(chunk),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("output never ended:\n{}", self.show())
                }
            }
        }
        let status = self.child.wait().unwrap();
        (self.bytes, status.exit_code())
    }

    fn show(&self) -> String {
        format!("{:?}", String::from_utf8_lossy(&self.bytes))
    }
}

/// Frames drawn in place: each one begins by hiding the cursor.
fn frame_count(bytes: &[u8]) -> usize {
    count(bytes, HIDE)
}

struct Interactive {
    bytes: Vec<u8>,
    /// Time from spawn until the first frame reached the terminal.
    revealed: Duration,
    code: u32,
}

/// Runs `wsp args` on a PTY with every transport held until the output shows
/// a first frame and an in-place redraw satisfying `shown`.
fn run_interactive(
    fixture: &mut Fixture,
    dir: &Path,
    args: &[&str],
    transports: usize,
    shown: impl Fn(&[u8]) -> bool,
) -> Interactive {
    let gate = fixture.arm_gate();
    let mut pty = Pty::spawn(fixture, gate, dir, args);
    fixture.gate().wait_entered(transports);
    pty.read_until("a frame, a redraw and the expected rows", |bytes| {
        frame_count(bytes) >= 2 && shown(bytes)
    });
    let revealed = pty.arrival(position(&pty.bytes, HIDE).unwrap());
    fixture.gate().release();
    let (bytes, code) = pty.finish();
    Interactive {
        bytes,
        revealed,
        code,
    }
}

/// Assertions every interactive run shares. `result` is text that only the
/// final result lines contain.
fn assert_interactive_contract(run: &Interactive, result: &str) {
    let bytes = &run.bytes;
    let transcript = format!("{:?}", String::from_utf8_lossy(bytes));
    assert_eq!(run.code, 0, "{transcript}");
    // Fast work stays invisible: nothing is drawn before the reveal delay.
    assert!(
        run.revealed >= REVEAL_DELAY,
        "first frame after {:?}: {transcript}",
        run.revealed
    );
    let first_hide = position(bytes, HIDE).unwrap();
    // Permanent lines may precede the first frame; its own preparation is a
    // line erase, and no other control may appear.
    let before = &bytes[..first_hide];
    assert!(
        before.ends_with(b"\r\x1b[2K") && !contains(&before[..before.len() - 4], b"\x1b"),
        "only a line erase may precede the first frame: {transcript}"
    );
    // The cursor is hidden for exactly one frame at a time: hides and shows
    // alternate, and the next redraw restores it and erases the old frame
    // before hiding it again.
    let mut cursor = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at..].starts_with(HIDE) {
            cursor.push(("hide", at));
            at += HIDE.len();
        } else if bytes[at..].starts_with(SHOW) {
            cursor.push(("show", at));
            at += SHOW.len();
        } else {
            at += 1;
        }
    }
    assert!(cursor.len() >= 4, "no in-place redraw: {transcript}");
    for (index, (kind, _)) in cursor.iter().enumerate() {
        assert_eq!(
            *kind,
            if index % 2 == 0 { "hide" } else { "show" },
            "cursor controls must alternate hide, show: {transcript}"
        );
    }
    assert_eq!(cursor.len() % 2, 0, "the cursor ends hidden: {transcript}");
    let redraw = &bytes[cursor[1].1..cursor[2].1];
    assert!(
        contains(redraw, b"\r") && (contains(redraw, ERASE_LINE) || contains(redraw, b"A\x1b[J")),
        "a redraw must erase the old frame: {transcript}"
    );
    // The cursor is visible again before the first result line, and nothing
    // hides it afterwards.
    let last_show = rposition(bytes, SHOW).unwrap();
    let last_hide = rposition(bytes, HIDE).unwrap();
    let result_at = position(&bytes[last_show..], result.as_bytes())
        .map(|offset| last_show + offset)
        .unwrap_or_else(|| panic!("result {result:?} missing: {transcript}"));
    assert!(
        last_hide < last_show && last_show < result_at,
        "cursor must be restored before the result: {transcript}"
    );
}

#[test]
fn single_fetch_redraws_in_place_and_restores_the_cursor_before_the_result() {
    let mut fixture = Fixture::new(&["alpha"], &[("solo", &["alpha"])]);
    let workspace = fixture.root.join("workspaces/solo");
    let run = run_interactive(&mut fixture, &workspace, &["repo", "fetch"], 1, |_| true);
    assert_interactive_contract(&run, "Fetched 1");
}

#[test]
fn aggregate_fetch_draws_a_row_per_repository_and_restores_the_cursor() {
    let mut fixture = Fixture::new(&["alpha", "bravo"], &[]);
    let root = fixture.root.clone();
    let run = run_interactive(
        &mut fixture,
        &root,
        &["repo", "fetch", "--all"],
        2,
        |bytes| {
            let drawn = &bytes[position(bytes, HIDE).unwrap()..];
            contains(drawn, b"alpha") && contains(drawn, b"bravo")
        },
    );
    assert!(
        contains(&run.bytes, b"\x1b[1A\x1b[J"),
        "a multi-row frame must be erased row by row: {:?}",
        String::from_utf8_lossy(&run.bytes)
    );
    assert_interactive_contract(&run, "Fetched 2");
}

#[test]
fn sync_draws_progress_in_place_and_restores_the_cursor_before_the_result() {
    let mut fixture = Fixture::new(&["alpha", "bravo"], &[("demo", &["alpha", "bravo"])]);
    let root = fixture.root.clone();
    let run = run_interactive(&mut fixture, &root, &["sync", "demo"], 2, |_| true);
    assert_interactive_contract(&run, "fast-forwarded");
}

/// What the invocation prints once a plain progress line has appeared while
/// both transports are held.
const PLAIN_PROGRESS: &[u8] = b"waiting for upstream";

#[test]
fn redirected_fetch_prints_plain_progress_without_terminal_controls() {
    let mut fixture = Fixture::new(&["alpha", "bravo"], &[]);
    let gate = fixture.arm_gate();
    let mut command = Command::new(WSP);
    command
        .args(["repo", "fetch", "--all"])
        .current_dir(&fixture.root)
        .env_clear()
        .envs(fixture.env())
        .envs(gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (send, chunks) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        while let Ok(count) = stderr.read(&mut buffer) {
            if count == 0 || send.send(buffer[..count].to_vec()).is_err() {
                break;
            }
        }
    });
    fixture.gate().wait_entered(2);
    let mut progress = Vec::new();
    while !contains(&progress, PLAIN_PROGRESS) {
        progress.extend(
            chunks
                .recv_timeout(WATCHDOG)
                .expect("plain progress never appeared"),
        );
    }
    fixture.gate().release();
    let output = {
        let mut stdout = child.stdout.take().unwrap();
        let mut captured = Vec::new();
        stdout.read_to_end(&mut captured).unwrap();
        captured
    };
    let status = child.wait().unwrap();
    reader.join().unwrap();
    progress.extend(chunks.try_iter().flatten());
    assert!(status.success());
    assert!(
        !has_terminal_control(&progress),
        "stderr: {:?}",
        String::from_utf8_lossy(&progress)
    );
    assert!(
        !has_terminal_control(&output),
        "stdout: {:?}",
        String::from_utf8_lossy(&output)
    );
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("Fetched 2 repo(s)"), "{output}");
}

#[test]
fn json_fetch_on_a_terminal_prints_plain_progress_without_terminal_controls() {
    let mut fixture = Fixture::new(&["alpha", "bravo"], &[]);
    let root = fixture.root.clone();
    let gate = fixture.arm_gate();
    let mut pty = Pty::spawn(&fixture, gate, &root, &["repo", "fetch", "--all", "--json"]);
    fixture.gate().wait_entered(2);
    pty.read_until("plain progress", |bytes| contains(bytes, PLAIN_PROGRESS));
    fixture.gate().release();
    let (bytes, code) = pty.finish();
    let transcript = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    assert_eq!(code, 0, "{transcript:?}");
    // The terminal turns each newline into CRLF; any other control is wsp's.
    assert!(
        !has_terminal_control(transcript.as_bytes()),
        "{transcript:?}"
    );
    let json = transcript
        .find('{')
        .map(|start| &transcript[start..])
        .unwrap_or_else(|| panic!("no JSON result: {transcript:?}"));
    let result: serde_json::Value = serde_json::from_str(json).unwrap();
    assert!(result.is_object(), "{result}");
}
