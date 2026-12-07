//! End-to-end tests for the `mtrg` binary: argument handling, headless status
//! output, and history/replay.
//!
//! Every command points `XDG_STATE_HOME` and `XDG_CONFIG_HOME` at private
//! temporary directories and either passes `--no-save` or an explicit history
//! path, so the real per-user state and configuration directories are never
//! touched. The GUI is never started: headless commands run with
//! `DISPLAY`/`WAYLAND_DISPLAY` removed, and the screenshot test is a parser
//! conflict that exits before the platform layer.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mtrg")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"));
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!(
                "mtrg-cli-e2e-{label}-{}-{serial}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create test directory: {error}"),
            }
        }
        panic!("cannot find a unique test directory");
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run<I, S>(state_home: &Path, args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(bin())
        .args(args)
        .env("XDG_STATE_HOME", state_home)
        .env("XDG_CONFIG_HOME", state_home.join("config"))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap_or_else(|error| panic!("cannot execute {}: {error}", bin()))
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_exit(output: &Output, expected: i32) {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "expected exit {expected}; stdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

#[test]
fn version_help_and_usage_errors_use_documented_exit_codes() {
    let temp = TempDir::new("meta");

    let version = run(temp.path(), ["--version"]);
    assert_exit(&version, 0);
    assert_eq!(
        stdout(&version).trim(),
        format!("mtrg {}", env!("CARGO_PKG_VERSION"))
    );

    let help = run(temp.path(), ["--help"]);
    assert_exit(&help, 0);
    let text = stdout(&help);
    assert!(text.contains("USAGE:"));
    assert!(text.contains("--headless"));
    assert!(text.contains("EXIT CODES:"));

    let unknown = run(temp.path(), ["--no-such-flag", "example.com"]);
    assert_exit(&unknown, 2);
    assert!(stderr(&unknown).contains("unknown option"));
    assert!(stderr(&unknown).contains("hint: try 'mtrg --help'"));

    let missing = run(temp.path(), ["--headless"]);
    assert_exit(&missing, 2);
    assert!(stderr(&missing).contains("expected a target host"));

    let conflict = run(
        temp.path(),
        ["--demo", "--headless", "--screenshot", "frame.ppm"],
    );
    assert_exit(&conflict, 2);
    assert!(stderr(&conflict).contains("conflicts"));
    assert!(!temp.join("frame.ppm").exists());
}

#[test]
fn headless_demo_reports_live_ticks() {
    let temp = TempDir::new("demo");
    let output = run(
        temp.path(),
        ["--demo", "--headless", "--duration-secs", "1", "--no-save"],
    );
    assert_exit(&output, 0);
    let text = stdout(&output);
    assert!(text.contains("transport=DEMO"), "stdout:\n{text}");
    assert!(text.contains("state=LIVE"), "stdout:\n{text}");
    assert!(text.contains("ticks="), "stdout:\n{text}");
    assert!(text.contains("target_loss="), "stdout:\n{text}");
    assert!(!stderr(&output).contains("error:"));
    assert!(
        !temp.join("config").exists(),
        "headless mode must not create the UI state file"
    );
}

#[test]
fn history_and_replay_round_trip() {
    let temp = TempDir::new("history");
    let history = temp.join("session.mtrg");
    let history_arg = history.display().to_string();
    let replay_arg = history.display().to_string();

    let record = run(
        temp.path(),
        [
            "--demo",
            "--headless",
            "--duration-secs",
            "1",
            "--history",
            &history_arg,
        ],
    );
    assert_exit(&record, 0);
    assert!(history.is_file(), "history file was not created");
    let history_len = fs::metadata(&history).expect("history metadata").len();
    assert!(
        history_len > 128,
        "history file is too short: {history_len}"
    );
    assert!(stdout(&record).contains(&history_arg));

    let replay = run(temp.path(), ["--replay", &replay_arg, "--headless"]);
    assert_exit(&replay, 0);
    let text = stdout(&replay);
    assert!(text.contains("replay:"), "stdout:\n{text}");
    assert!(text.contains("state=REPLAY"), "stdout:\n{text}");
    assert!(text.contains("ticks="), "stdout:\n{text}");
    assert!(text.contains("span="), "stdout:\n{text}");
}

#[test]
fn existing_history_path_degrades_to_memory_only() {
    let temp = TempDir::new("existing");
    let history = temp.join("occupied.mtrg");
    fs::write(&history, b"not a session").expect("seed existing history path");
    let history_arg = history.display().to_string();

    let output = run(
        temp.path(),
        [
            "--demo",
            "--headless",
            "--duration-secs",
            "0",
            "--history",
            &history_arg,
        ],
    );
    assert_exit(&output, 0);
    assert!(
        stderr(&output).contains("cannot create history file"),
        "stderr:\n{}",
        stderr(&output)
    );
    assert_eq!(
        fs::read(&history).expect("existing file remains readable"),
        b"not a session",
        "an existing history file must never be overwritten"
    );
}

#[cfg(unix)]
#[test]
fn headless_status_sanitizes_control_characters_in_history_paths() {
    let temp = TempDir::new("status-path");
    let history = temp.path().join("rec\n\u{1b}ord.mtrg");
    let arg = history.to_str().expect("utf-8 test path");
    let output = run(
        temp.path(),
        [
            "--demo",
            "--headless",
            "--duration-secs",
            "0",
            "--history",
            arg,
        ],
    );
    assert_exit(&output, 0);
    assert!(history.is_file(), "the real history path is still used");
    let out = stdout(&output);
    assert!(
        !out.contains('\u{1b}'),
        "an escape sequence reached stdout: {out:?}"
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "a control character in the path must not split a status line:\n{out:?}"
    );
    assert!(lines[0].starts_with("mtrg: "), "header: {:?}", lines[0]);
    assert!(lines[1].starts_with("final: "), "final: {:?}", lines[1]);
    assert!(
        out.contains("rec??ord.mtrg"),
        "the path was not sanitized: {out:?}"
    );
}

#[test]
fn runtime_errors_sanitize_control_characters_in_paths() {
    let temp = TempDir::new("sanitize");
    let weird = temp.path().join("missing\n\u{1b}name.mtrg");
    let arg = weird.to_str().expect("utf-8 test path");
    let output = run(temp.path(), ["--replay", arg]);
    assert_exit(&output, 1);
    let err = stderr(&output);
    assert!(err.contains("cannot open"), "stderr:\n{err}");
    assert!(
        !err.contains('\u{1b}'),
        "an escape sequence reached stderr: {err:?}"
    );
    assert_eq!(
        err.lines().count(),
        1,
        "an embedded newline split the error line: {err:?}"
    );
    assert!(
        err.contains('?'),
        "the control characters were not replaced"
    );
}

#[test]
fn closed_stdout_pipe_exits_zero_without_panic() {
    let temp = TempDir::new("pipe");
    let mut child = Command::new(bin())
        .args(["--demo", "--headless", "--duration-secs", "2", "--no-save"])
        .env("XDG_STATE_HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path().join("config"))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mtrg");
    // Close the read end immediately; the next stdout write must be treated as
    // a clean stop, not a panic or a runtime error.
    drop(child.stdout.take());
    let output = child.wait_with_output().expect("wait for mtrg");
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "closed pipe must exit 0; stderr:\n{err}"
    );
    assert!(
        !err.contains("panicked"),
        "closed pipe must not panic; stderr:\n{err}"
    );
}
