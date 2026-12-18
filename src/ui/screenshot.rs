//! Deterministic binary PPM (P6) screenshot writer.
//!
//! The platform smoke tests compare these frames without a display. The writer
//! is intentionally simple: `P6`, decimal dimensions, maximum value 255, then
//! RGB bytes in row-major order.
//!
//! Screenshots are user-named output files. They are opened with `create_new`
//! so an existing file is never truncated or overwritten.

use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::ui::canvas::Canvas;

const WRITER_CAPACITY: usize = 64 * 1024;

/// Write `canvas` as a binary PPM at `path`, refusing to replace anything.
///
/// If `path` already exists, the writer returns [`io::ErrorKind::AlreadyExists`]
/// with a message naming the path and leaves the file byte-for-byte untouched.
pub fn write_ppm(path: &Path, canvas: &Canvas) -> io::Result<()> {
    let width = canvas.width();
    let height = canvas.height();
    if width == 0 || height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot write an empty canvas to PPM",
        ));
    }
    let width_usize = width as usize;
    let pixels = canvas.pixels();
    if pixels.len() != width_usize.saturating_mul(height as usize) {
        return Err(io::Error::other(
            "canvas pixel buffer length does not match dimensions",
        ));
    }

    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("screenshot path already exists: {}", path.display()),
                )
            } else {
                error
            }
        })?;
    let mut writer = BufWriter::with_capacity(WRITER_CAPACITY, file);
    let result = (|| -> io::Result<()> {
        write!(writer, "P6\n{width} {height}\n255\n")?;

        let mut row = Vec::with_capacity(width_usize.saturating_mul(3));
        for scanline in pixels.chunks_exact(width_usize) {
            row.clear();
            for &pixel in scanline {
                row.push(((pixel >> 16) & 0xFF) as u8);
                row.push(((pixel >> 8) & 0xFF) as u8);
                row.push((pixel & 0xFF) as u8);
            }
            writer.write_all(&row)?;
        }
        writer.flush()
    })();
    if result.is_err() {
        drop(writer);
        let _ = std::fs::remove_file(path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::canvas::Rect;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            for _ in 0..100 {
                let serial = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("mtrg-ppm-test-{}-{serial}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create temp dir: {error}"),
                }
            }
            panic!("cannot find a unique temp dir");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ppm_header_and_rgb_order_are_deterministic() {
        let temp = TempDir::new();
        let path = temp.0.join("frame.ppm");
        let mut canvas = Canvas::new(2, 2);
        canvas.pixel(0, 0, 0x00FF_0000);
        canvas.pixel(1, 0, 0x0000_FF00);
        canvas.pixel(0, 1, 0x0000_00FF);
        canvas.pixel(1, 1, 0x0012_3456);
        // Active clip rects must not affect full-frame screenshot capture.
        canvas.set_clip(Some(Rect::new(0, 0, 1, 1)));

        write_ppm(&path, &canvas).expect("write ppm");
        let bytes = fs::read(&path).expect("read ppm");
        let header = b"P6\n2 2\n255\n";
        assert_eq!(&bytes[..header.len()], header);
        assert_eq!(
            &bytes[header.len()..],
            &[255, 0, 0, 0, 255, 0, 0, 0, 255, 0x12, 0x34, 0x56]
        );
    }

    #[test]
    fn existing_file_is_never_replaced() {
        let temp = TempDir::new();
        let path = temp.0.join("frame.ppm");
        let mut canvas = Canvas::new(1, 1);
        write_ppm(&path, &canvas).expect("first write");
        let original = fs::read(&path).expect("read first frame");

        canvas.pixel(0, 0, 0x00AB_CDEF);
        let error = write_ppm(&path, &canvas).expect_err("second write must fail");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            error.to_string().contains("already exists"),
            "clear message: {error}"
        );
        assert_eq!(fs::read(&path).expect("read unchanged frame"), original);
    }

    #[test]
    fn existing_arbitrary_file_is_untouched() {
        let temp = TempDir::new();
        let path = temp.0.join("existing.dat");
        fs::write(&path, b"do not overwrite").expect("seed file");
        let canvas = Canvas::new(1, 1);
        let error = write_ppm(&path, &canvas).expect_err("must not overwrite existing file");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).expect("read file"), b"do not overwrite");
    }

    #[test]
    fn empty_canvas_is_rejected() {
        let temp = TempDir::new();
        let path = temp.0.join("empty.ppm");
        let canvas = Canvas::new(0, 10);
        let error = write_ppm(&path, &canvas).expect_err("empty canvas");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!path.exists());
    }
}
