//! Hermetic tests for `scripts/check-unsafe.sh`.
//!
//! The auditor is the quality gate that keeps `unsafe` quarantined. These tests
//! run it against temporary repository trees (`src/` and `tests/`) so positive,
//! negative, and bypass cases are covered without touching the real sources.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new() -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("mtrg-unsafe-test-{}-{unique}", std::process::id()));
        fs::create_dir_all(&root).expect("create temp tree");
        Self { root }
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, contents).expect("write source");
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join("check-unsafe.sh")
}

fn run_audit(root: &Path) -> std::process::Output {
    Command::new("sh")
        .arg(script())
        .env("MTRG_UNSAFE_ROOT", root)
        .output()
        .expect("run check-unsafe.sh")
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn real_source_tree_passes_the_audit() {
    let output = Command::new("sh")
        .arg(script())
        .env_remove("MTRG_UNSAFE_ROOT")
        .output()
        .expect("run check-unsafe.sh");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        stderr(&output)
    );
}

#[test]
fn unsafe_outside_the_allowlist_is_rejected() {
    let tree = TempTree::new();
    tree.write("src/anywhere.rs", "fn f() { unsafe { } }\n");
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("src/anywhere.rs:1: unsafe outside the allowlist"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn tests_sources_are_scanned_too() {
    let tree = TempTree::new();
    tree.write("tests/aux.rs", "fn f() { unsafe { } }\n");
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("tests/aux.rs:1: unsafe outside the allowlist"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn missing_safety_comment_is_rejected_in_an_allowed_file() {
    let tree = TempTree::new();
    tree.write("src/platform/sys.rs", "fn f() { unsafe { } }\n");
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("without a nearby SAFETY"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn safety_comment_allows_an_allowlisted_block() {
    let tree = TempTree::new();
    tree.write(
        "src/platform/sys.rs",
        "// SAFETY: test invariant\nfn f() { unsafe { } }\n",
    );
    let output = run_audit(&tree.root);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
}

#[test]
fn comments_and_literals_do_not_count_as_unsafe_code() {
    let tree = TempTree::new();
    tree.write(
        "src/plain.rs",
        concat!(
            "// unsafe { in a comment }\n",
            "//! Prose mentioning unsafe and [`unsafe`] links.\n",
            "/* outer /* nested unsafe */ still a comment */\n",
            "const TEXT: &str = \"unsafe { in a string }\";\n",
            "const COMMENT_TEXT: &str = \"// unsafe and /* unsafe */\";\n",
            "const BYTES: &[u8] = b\"unsafe\";\n",
            "const RAW: &str = r##\"a \"unsafe\" { b\"##;\n",
            "const RAW_BYTES: &[u8] = br#\"unsafe\"#;\n",
            "const C_STRING: &std::ffi::CStr = c\"unsafe\";\n",
            "const LETTER: char = 'u';\n",
            "const ESCAPED: char = '\\'';\n",
            "struct Borrowed<'a>(&'a str);\n",
            "#![allow(unsafe_code)]\n",
        ),
    );
    let output = run_audit(&tree.root);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
}

#[test]
fn unsafe_code_lint_and_identifiers_are_not_tokens() {
    let tree = TempTree::new();
    tree.write(
        "src/plain.rs",
        "#![doc = \"unsafe\"]\n#![allow(unsafe_code)]\nconst unsafe_code: u8 = 1;\n",
    );
    let output = run_audit(&tree.root);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
}

#[test]
fn unsafe_fn_and_impl_require_safety_comments() {
    let tree = TempTree::new();
    tree.write(
        "src/probe/windows.rs",
        "unsafe fn f() {}\nunsafe impl Send for X {}\n",
    );
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert_eq!(
        stderr(&output).matches("without a nearby SAFETY").count(),
        2,
        "{}",
        stderr(&output)
    );
}

#[test]
fn unsafe_extern_blocks_require_safety_comments() {
    let tree = TempTree::new();
    tree.write(
        "src/platform/x11.rs",
        "unsafe extern \"C\" {\n    fn f();\n}\n",
    );
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("without a nearby SAFETY"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn split_line_unsafe_block_is_detected_with_its_line_number() {
    let tree = TempTree::new();
    tree.write("src/plain.rs", "fn f() {\n    unsafe\n    { }\n}\n");
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("src/plain.rs:2: unsafe outside the allowlist"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn attribute_prefixed_unsafe_items_are_detected() {
    let tree = TempTree::new();
    tree.write(
        "src/plain.rs",
        "#[allow(unused)]\nunsafe fn f() {}\n#[unsafe(no_mangle)]\npub extern \"C\" fn g() {}\n",
    );
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    let text = stderr(&output);
    assert!(
        text.contains("src/plain.rs:2: unsafe outside the allowlist"),
        "{text}"
    );
    assert!(
        text.contains("src/plain.rs:3: unsafe outside the allowlist"),
        "{text}"
    );
}

#[test]
fn macro_token_unsafe_is_detected() {
    let tree = TempTree::new();
    tree.write("src/plain.rs", "fn f() {\n    log!(unsafe { });\n}\n");
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("src/plain.rs:2: unsafe outside the allowlist"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn safety_comment_more_than_five_lines_away_is_rejected() {
    let tree = TempTree::new();
    tree.write(
        "src/platform/sys.rs",
        "// SAFETY: too far away\n\n\n\n\n\nfn f() { unsafe { } }\n",
    );
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("src/platform/sys.rs:7: unsafe without a nearby SAFETY"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn safety_comment_five_lines_before_is_accepted() {
    let tree = TempTree::new();
    tree.write(
        "src/platform/sys.rs",
        "// SAFETY: exactly at the boundary\n\n\n\n\nfn f() { unsafe { } }\n",
    );
    let output = run_audit(&tree.root);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
}

#[test]
fn safety_text_inside_a_literal_or_string_does_not_count() {
    let tree = TempTree::new();
    tree.write(
        "src/platform/sys.rs",
        "const NOTE: &str = \"SAFETY:\";\nfn f() { unsafe { } }\n",
    );
    let output = run_audit(&tree.root);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("without a nearby SAFETY"),
        "{}",
        stderr(&output)
    );
}
