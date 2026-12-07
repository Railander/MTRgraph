//! End-to-end tests for the `mtrg` binary: argument handling and headless
//! status output.
//!
//! Every command points `XDG_STATE_HOME` and `XDG_CONFIG_HOME` at private
//! temporary directories so the real per-user directories are never touched.
//! The GUI is never started: headless commands run with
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
        ["--demo", "--headless", "--duration-secs", "1"],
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
fn closed_stdout_pipe_exits_zero_without_panic() {
    let temp = TempDir::new("pipe");
    let mut child = Command::new(bin())
        .args(["--demo", "--headless", "--duration-secs", "2"])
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
