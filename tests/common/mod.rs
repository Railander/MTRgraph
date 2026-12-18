//! Shared helpers for integration tests under `tests/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// RAII temporary directory rooted under `CARGO_TARGET_TMPDIR`.
#[allow(dead_code)]
pub struct TempDir(PathBuf);

#[allow(dead_code)]
impl TempDir {
    pub fn new(prefix: &str, label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"));
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!(
                "mtrg-{prefix}-{label}-{}-{serial}",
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

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn write(&self, relative: &str, contents: &str) {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, contents).expect("write test file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `DISPLAY` values safe for private GUI smoke runs: non-zero display numbers
/// such as `:99` or `:98.0`. `:0`, `:0.0`, empty, and unparsable values are refused.
#[allow(dead_code)]
pub fn private_display(display: &str) -> bool {
    let Some((_, after_colon)) = display.rsplit_once(':') else {
        return false;
    };
    let number = after_colon.split('.').next().unwrap_or("");
    number
        .parse::<u32>()
        .map(|number| number != 0)
        .unwrap_or(false)
}
