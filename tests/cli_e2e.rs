//! End-to-end tests for the `mtrg` binary: argument handling and headless
//! status output.
//!
//! Every command points `XDG_STATE_HOME` and `XDG_CONFIG_HOME` at private
//! temporary directories so the real per-user directories are never touched.
//! The GUI is never started: headless commands run with
//! `DISPLAY`/`WAYLAND_DISPLAY` removed, and the screenshot test is a parser
//! conflict that exits before the platform layer.

mod common;

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mtrg")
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
    let temp = TempDir::new("cli-e2e", "meta");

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

    let conflict_path = temp.join("frame.ppm");
    let conflict = run(
        temp.path(),
        [
            OsStr::new("--demo"),
            OsStr::new("--headless"),
            OsStr::new("--screenshot"),
            conflict_path.as_os_str(),
        ],
    );
    assert_exit(&conflict, 2);
    assert!(stderr(&conflict).contains("conflicts"));
    assert!(!conflict_path.exists());
}

#[test]
fn headless_demo_reports_live_ticks() {
    let temp = TempDir::new("cli-e2e", "demo");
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
    let temp = TempDir::new("cli-e2e", "pipe");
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

fn read_u32_le<R: Read>(reader: &mut R) -> Option<u32> {
    let mut buf = [0_u8; 4];
    match reader.read_exact(&mut buf) {
        Ok(()) => Some(u32::from_le_bytes(buf)),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => None,
        Err(error) => panic!("failed reading stdio-ui u32: {error}"),
    }
}

#[test]
fn stdio_ui_demo_streams_documented_wire_frames_and_exits_cleanly() {
    let temp = TempDir::new("cli-e2e", "stdio-ui");
    let mut child = Command::new(bin())
        .args(["--demo", "--stdio-ui"])
        .env("XDG_STATE_HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.join("config"))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mtrg --stdio-ui");

    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");

    // Drive a realistic web-bridge session: resize, pointer hover, key, clean quit.
    let writer = std::thread::spawn(move || {
        writeln!(stdin, "R 1024 720").expect("write resize");
        writeln!(stdin, "M 420 260").expect("write hover");
        writeln!(stdin, "K C:r").expect("write key");
        stdin.flush().expect("flush commands");
        std::thread::sleep(std::time::Duration::from_millis(120));
        writeln!(stdin, "Q").expect("write quit");
        stdin.flush().expect("flush quit");
    });

    let mut pixel_frames = 0_u32;
    let mut seen_resized_frame = false;
    let mut title_frames = 0_u32;
    let mut close_frames = 0_u32;

    loop {
        let mut kind = [0_u8; 1];
        match stdout.read_exact(&mut kind) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => panic!("failed reading stdio-ui frame kind: {error}"),
        }
        let payload_len = read_u32_le(&mut stdout).expect("payload len") as usize;
        let mut payload = vec![0_u8; payload_len];
        stdout.read_exact(&mut payload).expect("frame payload");

        match kind[0] {
            1 => {
                // FRAME_KIND_PIXELS: [u16 le w, h, rx, ry, rw, rh] + RGB RLE stream.
                assert!(payload.len() >= 12, "truncated pixel frame header");
                let u16_at = |offset: usize| -> u16 {
                    u16::from_le_bytes([payload[offset], payload[offset + 1]])
                };
                let w = u16_at(0);
                let h = u16_at(2);
                let rx = u16_at(4);
                let ry = u16_at(6);
                let rw = u16_at(8);
                let rh = u16_at(10);
                assert!(w > 0 && h > 0 && rw > 0 && rh > 0, "empty pixel frame");
                assert!(rx + rw <= w && ry + rh <= h, "dirty rect out of bounds");

                let mut pos = 12_usize;
                let mut decoded_pixels = 0_u64;
                while pos < payload.len() {
                    let ctrl = payload[pos];
                    pos += 1;
                    if ctrl < 128 {
                        let count = u64::from(ctrl) + 1;
                        assert!(pos + 3 <= payload.len(), "truncated RLE repeat");
                        pos += 3;
                        decoded_pixels += count;
                    } else {
                        let count = usize::from(ctrl & 0x7f) + 1;
                        assert!(pos + count * 3 <= payload.len(), "truncated RLE literal");
                        pos += count * 3;
                        decoded_pixels += count as u64;
                    }
                }
                assert_eq!(
                    decoded_pixels,
                    u64::from(rw) * u64::from(rh),
                    "RLE pixel count must match dirty rect {rw}x{rh}"
                );
                if w == 1024 && h == 720 {
                    seen_resized_frame = true;
                }
                pixel_frames += 1;
            }
            2 => {
                // FRAME_KIND_TITLE: UTF-8 window title.
                let title = String::from_utf8(payload).expect("utf8 title");
                assert_eq!(title, "demo", "unexpected stdio-ui title: {title}");
                title_frames += 1;
            }
            3 => {
                // FRAME_KIND_CLIPBOARD: UTF-8 text.
                let _ = String::from_utf8(payload).expect("utf8 clipboard");
            }
            4 => {
                // FRAME_KIND_CLOSE: empty payload.
                assert!(payload.is_empty(), "close frame must have empty payload");
                close_frames += 1;
            }
            other => panic!("unexpected undocumented stdio-ui frame kind: {other}"),
        }
    }

    writer.join().expect("writer thread");
    let output = child.wait_with_output().expect("wait mtrg --stdio-ui");
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdio-ui must exit 0; stderr:\n{err}"
    );
    assert!(pixel_frames >= 1, "expected at least one pixel frame");
    assert!(seen_resized_frame, "expected resized 1024x720 pixel frame");
    assert!(title_frames >= 1, "expected at least one title frame");
    assert_eq!(close_frames, 1, "expected exactly one close frame");
}
