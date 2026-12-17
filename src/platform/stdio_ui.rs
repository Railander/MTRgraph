//! Stdio framebuffer and input backend (`--stdio-ui`).
//!
//! Renders [`UiApp`] into a software [`Canvas`] and streams RLE-compressed
//! dirty rectangles over stdout while reading newline-delimited ASCII input
//! events from stdin. Used to embed MTRgraph inside remote/browser hosts
//! without X11, Win32, network sockets, or third-party dependencies.
//!
//! # Wire Protocol
//!
//! **Stdin** (newline-delimited ASCII, bounded line length):
//! - `R <w> <h>` — resize canvas (`MIN_WINDOW_WIDTH..=MAX_DIMENSION`)
//! - `M <x> <y>` — mouse move
//! - `D <x> <y> <btn>` — mouse down (`0` = Left, `1` = Middle, `2` = Right)
//! - `U <x> <y> <btn>` — mouse up
//! - `W <x> <y> <delta>` — scroll wheel (signed delta)
//! - `K <name>` — key (`Esc`, `Space`, `Left`, `Right`, `Up`, `Down`, `F1`,
//!   `Plus`, `Minus`, `Enter`, `Tab`, `Backspace`, `Delete`, `Copy`, `Cut`,
//!   `SelectAll`, or `C:<single-char>`)
//! - `F <0|1>` — window focus
//! - `Q` — close
//!
//! **Stdout** (binary frames `[u8 kind][u32 le payload_len][payload]`):
//! - `1` (Frame): `[u16 le w][u16 le h][u16 le rx][u16 le ry][u16 le rw][u16 le rh]`
//!   followed by RGB RLE stream for the dirty rectangle `(rx, ry, rw, rh)`:
//!   - control byte `b < 128`: repeat the following 3-byte `(R, G, B)` pixel
//!     `b + 1` times (`1..=128`).
//!   - control byte `b >= 128`: `(b & 0x7f) + 1` literal RGB pixels follow.
//! - `2` (Title): UTF-8 window title string.
//! - `3` (Clipboard): UTF-8 text copied to clipboard.
//! - `4` (Close): empty payload; the UI requested window closure.

use std::io::{self, BufRead, BufWriter, Write};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crate::platform::sys;
use crate::ui::canvas::{Canvas, MAX_DIMENSION};
use crate::ui::{Key, MouseButton, UiApp, UiEvent, WindowCommand};

const FRAME_KIND_PIXELS: u8 = 1;
const FRAME_KIND_TITLE: u8 = 2;
const FRAME_KIND_CLIPBOARD: u8 = 3;
const FRAME_KIND_CLOSE: u8 = 4;

const MAX_INPUT_LINE_BYTES: usize = 256;
const INPUT_QUEUE_CAP: usize = 256;
const ACTIVE_TICK: Duration = Duration::from_millis(16);
const IDLE_TICK: Duration = Duration::from_millis(33);

/// Run the platform-neutral [`UiApp`] over stdin/stdout until closed.
pub fn run(mut app: UiApp, width: u32, height: u32) -> io::Result<UiApp> {
    let stop = sys::install_stop_flag();
    let min_size = app.minimum_window_size();
    let init_w = width.max(min_size.0).min(MAX_DIMENSION);
    let init_h = height.max(min_size.1).min(MAX_DIMENSION);

    let mut canvas = Canvas::new(init_w, init_h);
    let _ = app.handle(UiEvent::Resize {
        width: init_w,
        height: init_h,
    });

    let (tx, rx) = mpsc::sync_channel::<UiEvent>(INPUT_QUEUE_CAP);
    thread::Builder::new()
        .name("mtrg-stdio-in".to_string())
        .spawn(move || read_stdin_loop(tx))
        .map_err(|err| io::Error::other(format!("cannot spawn stdin reader: {err}")))?;

    let stdout = io::stdout();
    let mut writer = BufWriter::with_capacity(64 * 1024, stdout.lock());
    let mut prev_pixels: Vec<u32> = Vec::new();
    let mut prev_size: (u32, u32) = (0, 0);
    let mut payload_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut dirty = true;
    let mut last_activity = Instant::now();

    if let Some(title) = app.take_title_update() {
        if write_frame(&mut writer, FRAME_KIND_TITLE, title.as_bytes()).is_err() {
            return Ok(app);
        }
    }

    while !stop.load(Ordering::Relaxed) && !app.wants_quit() {
        let wait = if dirty || app.needs_redraw() {
            Duration::ZERO
        } else if last_activity.elapsed() < Duration::from_secs(2) {
            ACTIVE_TICK
        } else {
            IDLE_TICK
        };

        match rx.recv_timeout(wait) {
            Ok(event) => {
                last_activity = Instant::now();
                apply_event(&mut app, &mut canvas, event, &mut dirty);
                // Drain burst pointer/wheel events in one frame to avoid queue lag.
                for _ in 0..128 {
                    match rx.try_recv() {
                        Ok(next) => apply_event(&mut app, &mut canvas, next, &mut dirty),
                        Err(_) => break,
                    }
                    if app.wants_quit() {
                        break;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let _ = app.handle(UiEvent::Close);
                break;
            }
        }

        if app.wants_quit() {
            break;
        }

        if app.update() {
            dirty = true;
        }

        if let Some(text) = app.take_clipboard_text() {
            if write_frame(&mut writer, FRAME_KIND_CLIPBOARD, text.as_bytes()).is_err() {
                break;
            }
        }

        if let Some(cmd) = app.take_window_command() {
            match cmd {
                WindowCommand::Close => {
                    let _ = write_frame(&mut writer, FRAME_KIND_CLOSE, &[]);
                    break;
                }
                WindowCommand::ResetSize(w, h) => {
                    let min = app.minimum_window_size();
                    let nw = w.max(min.0).min(MAX_DIMENSION);
                    let nh = h.max(min.1).min(MAX_DIMENSION);
                    canvas.resize(nw, nh);
                    let _ = app.handle(UiEvent::Resize {
                        width: nw,
                        height: nh,
                    });
                    dirty = true;
                }
                WindowCommand::Minimize | WindowCommand::ToggleMaximize => {}
            }
        }

        if let Some(title) = app.take_title_update() {
            if write_frame(&mut writer, FRAME_KIND_TITLE, title.as_bytes()).is_err() {
                break;
            }
        }

        if dirty || app.needs_redraw() {
            app.draw(&mut canvas);
            let w = canvas.width();
            let h = canvas.height();
            let pixels = canvas.pixels();

            let rect = if prev_size != (w, h) || prev_pixels.len() != pixels.len() {
                Some((0, 0, w, h))
            } else {
                dirty_bounds(&prev_pixels, pixels, w, h)
            };

            if let Some(dirty_rect) = rect {
                encode_rle_rect(pixels, (w, h), dirty_rect, &mut payload_buf);
                if write_frame(&mut writer, FRAME_KIND_PIXELS, &payload_buf).is_err() {
                    break;
                }
                prev_pixels.clear();
                prev_pixels.extend_from_slice(pixels);
                prev_size = (w, h);
            }

            app.after_draw(&canvas);
            dirty = false;
        } else {
            app.after_draw(&canvas);
        }
    }

    let _ = write_frame(&mut writer, FRAME_KIND_CLOSE, &[]);
    Ok(app)
}

fn apply_event(app: &mut UiApp, canvas: &mut Canvas, event: UiEvent, dirty: &mut bool) {
    match event {
        UiEvent::Resize { width, height } => {
            let min = app.minimum_window_size();
            let w = width.max(min.0).min(MAX_DIMENSION);
            let h = height.max(min.1).min(MAX_DIMENSION);
            canvas.resize(w, h);
            if app.handle(UiEvent::Resize {
                width: w,
                height: h,
            }) {
                *dirty = true;
            }
            *dirty = true;
        }
        other => {
            if app.handle(other) {
                *dirty = true;
            }
        }
    }
}

fn read_stdin_loop(tx: mpsc::SyncSender<UiEvent>) {
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut line = String::new();
    loop {
        line.clear();
        let read = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(_) => break,
        };
        if read == 0 {
            let _ = tx.send(UiEvent::Close);
            break;
        }
        if line.len() > MAX_INPUT_LINE_BYTES {
            continue;
        }
        if let Some(event) = parse_input_line(&line) {
            let is_close = matches!(event, UiEvent::Close);
            if tx.send(event).is_err() || is_close {
                break;
            }
        }
    }
}

/// Parse one ASCII stdin command into a [`UiEvent`]. Malformed lines return `None`.
pub(crate) fn parse_input_line(line: &str) -> Option<UiEvent> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.splitn(4, ' ');
    let op = parts.next()?;
    match op {
        "Q" => Some(UiEvent::Close),
        "F" => {
            let flag = parts.next()?;
            Some(UiEvent::Focus(flag != "0"))
        }
        "R" => {
            let w: u32 = parts.next()?.parse().ok()?;
            let h: u32 = parts.next()?.parse().ok()?;
            if w == 0 || h == 0 {
                return None;
            }
            Some(UiEvent::Resize {
                width: w.min(MAX_DIMENSION),
                height: h.min(MAX_DIMENSION),
            })
        }
        "M" => {
            let x: i32 = parts.next()?.parse().ok()?;
            let y: i32 = parts.next()?.parse().ok()?;
            Some(UiEvent::MouseMove { x, y })
        }
        "D" | "U" => {
            let x: i32 = parts.next()?.parse().ok()?;
            let y: i32 = parts.next()?.parse().ok()?;
            let btn = match parts.next()? {
                "0" => MouseButton::Left,
                "1" => MouseButton::Middle,
                "2" => MouseButton::Right,
                _ => return None,
            };
            if op == "D" {
                Some(UiEvent::MouseDown { x, y, button: btn })
            } else {
                Some(UiEvent::MouseUp { x, y, button: btn })
            }
        }
        "W" => {
            let x: i32 = parts.next()?.parse().ok()?;
            let y: i32 = parts.next()?.parse().ok()?;
            let delta: i32 = parts.next()?.parse().ok()?;
            Some(UiEvent::Wheel { x, y, delta })
        }
        "K" => {
            let token = trimmed.strip_prefix("K ")?;
            let key = parse_key_token(token)?;
            Some(UiEvent::Key { key })
        }
        _ => None,
    }
}

fn parse_key_token(token: &str) -> Option<Key> {
    if let Some(rest) = token.strip_prefix("C:") {
        let mut chars = rest.chars();
        let ch = chars.next()?;
        if chars.next().is_some() || ch.is_control() {
            return None;
        }
        return Some(Key::Char(ch));
    }
    match token {
        "Esc" => Some(Key::Escape),
        "Space" => Some(Key::Space),
        "Left" => Some(Key::Left),
        "Right" => Some(Key::Right),
        "Up" => Some(Key::Up),
        "Down" => Some(Key::Down),
        "F1" => Some(Key::F1),
        "Plus" => Some(Key::Plus),
        "Minus" => Some(Key::Minus),
        "Enter" => Some(Key::Enter),
        "Tab" => Some(Key::Tab),
        "Backspace" => Some(Key::Backspace),
        "Delete" => Some(Key::Delete),
        "Copy" => Some(Key::Copy),
        "Cut" => Some(Key::Cut),
        "SelectAll" => Some(Key::SelectAll),
        _ => None,
    }
}

/// Find the minimal bounding box `(x, y, w, h)` containing all changed pixels.
pub(crate) fn dirty_bounds(
    prev: &[u32],
    curr: &[u32],
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let w = width as usize;
    let h = height as usize;
    if prev.len() != w * h || curr.len() != w * h || w == 0 || h == 0 {
        return None;
    }

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;

    for y in 0..h {
        let row = y * w;
        let p_row = &prev[row..row + w];
        let c_row = &curr[row..row + w];
        if p_row == c_row {
            continue;
        }
        if y < min_y {
            min_y = y;
        }
        max_y = y;
        let mut x = 0;
        while x < w && p_row[x] == c_row[x] {
            x += 1;
        }
        if x < min_x {
            min_x = x;
        }
        let mut rx = w - 1;
        while rx > max_x && p_row[rx] == c_row[rx] {
            rx -= 1;
        }
        if rx > max_x {
            max_x = rx;
        }
    }

    if min_x >= w || min_y >= h {
        return None;
    }
    Some((
        min_x as u32,
        min_y as u32,
        (max_x - min_x + 1) as u32,
        (max_y - min_y + 1) as u32,
    ))
}

/// Encode dirty rectangle `(rx, ry, rw, rh)` from `0x00RRGGBB` pixels into RGB RLE.
pub(crate) fn encode_rle_rect(
    pixels: &[u32],
    canvas_size: (u32, u32),
    rect: (u32, u32, u32, u32),
    out: &mut Vec<u8>,
) {
    let (canvas_w, canvas_h) = canvas_size;
    let (rx, ry, rw, rh) = rect;
    out.clear();
    out.extend_from_slice(&(canvas_w as u16).to_le_bytes());
    out.extend_from_slice(&(canvas_h as u16).to_le_bytes());
    out.extend_from_slice(&(rx as u16).to_le_bytes());
    out.extend_from_slice(&(ry as u16).to_le_bytes());
    out.extend_from_slice(&(rw as u16).to_le_bytes());
    out.extend_from_slice(&(rh as u16).to_le_bytes());

    let stride = canvas_w as usize;
    let x0 = rx as usize;
    let y0 = ry as usize;
    let w = rw as usize;
    let h = rh as usize;
    let mut lit_buf: Vec<u32> = Vec::with_capacity(128);

    let flush_literals = |lits: &mut Vec<u32>, dst: &mut Vec<u8>| {
        if lits.is_empty() {
            return;
        }
        dst.push(0x80 | ((lits.len() - 1) as u8));
        for &px in lits.iter() {
            dst.push(((px >> 16) & 0xff) as u8);
            dst.push(((px >> 8) & 0xff) as u8);
            dst.push((px & 0xff) as u8);
        }
        lits.clear();
    };

    for row in y0..y0 + h {
        let base = row * stride + x0;
        let slice = &pixels[base..base + w];
        let mut i = 0;
        while i < w {
            let px = slice[i] & 0x00ff_ffff;
            let mut run = 1usize;
            while i + run < w && run < 128 && (slice[i + run] & 0x00ff_ffff) == px {
                run += 1;
            }
            if run >= 2 {
                flush_literals(&mut lit_buf, out);
                out.push((run - 1) as u8);
                out.push(((px >> 16) & 0xff) as u8);
                out.push(((px >> 8) & 0xff) as u8);
                out.push((px & 0xff) as u8);
                i += run;
            } else {
                lit_buf.push(px);
                if lit_buf.len() == 128 {
                    flush_literals(&mut lit_buf, out);
                }
                i += 1;
            }
        }
        flush_literals(&mut lit_buf, out);
    }
}

fn write_frame<W: Write>(writer: &mut W, kind: u8, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame exceeds 4 GiB"))?;
    let mut header = [0u8; 5];
    header[0] = kind;
    header[1..5].copy_from_slice(&len.to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(payload)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_rle_rect(buf: &[u8]) -> (u16, u16, u16, u16, u16, u16, Vec<u32>) {
        let cw = u16::from_le_bytes([buf[0], buf[1]]);
        let ch = u16::from_le_bytes([buf[2], buf[3]]);
        let rx = u16::from_le_bytes([buf[4], buf[5]]);
        let ry = u16::from_le_bytes([buf[6], buf[7]]);
        let rw = u16::from_le_bytes([buf[8], buf[9]]);
        let rh = u16::from_le_bytes([buf[10], buf[11]]);
        let mut out = Vec::with_capacity(usize::from(rw) * usize::from(rh));
        let mut i = 12;
        while i < buf.len() {
            let ctl = buf[i];
            i += 1;
            if ctl < 128 {
                let count = usize::from(ctl) + 1;
                let px = (u32::from(buf[i]) << 16)
                    | (u32::from(buf[i + 1]) << 8)
                    | u32::from(buf[i + 2]);
                i += 3;
                out.extend(std::iter::repeat_n(px, count));
            } else {
                let count = usize::from(ctl & 0x7f) + 1;
                for _ in 0..count {
                    let px = (u32::from(buf[i]) << 16)
                        | (u32::from(buf[i + 1]) << 8)
                        | u32::from(buf[i + 2]);
                    i += 3;
                    out.push(px);
                }
            }
        }
        (cw, ch, rx, ry, rw, rh, out)
    }

    #[test]
    fn parse_input_line_handles_valid_and_invalid_events() {
        assert_eq!(
            parse_input_line("R 1280 820\n"),
            Some(UiEvent::Resize {
                width: 1280,
                height: 820
            })
        );
        assert_eq!(
            parse_input_line("D 42 99 2\n"),
            Some(UiEvent::MouseDown {
                x: 42,
                y: 99,
                button: MouseButton::Right
            })
        );
        assert_eq!(
            parse_input_line("K C:a\n"),
            Some(UiEvent::Key {
                key: Key::Char('a')
            })
        );
        assert_eq!(
            parse_input_line("K Space\n"),
            Some(UiEvent::Key { key: Key::Space })
        );
        assert_eq!(parse_input_line("Q\n"), Some(UiEvent::Close));
        assert_eq!(parse_input_line("R 0 100\n"), None);
        assert_eq!(parse_input_line("D 1 2 9\n"), None);
        assert_eq!(parse_input_line("K C:ab\n"), None);
        assert_eq!(parse_input_line("NOPE\n"), None);
    }

    #[test]
    fn dirty_bounds_returns_minimal_changed_rect() {
        let prev = vec![0x112233u32; 16];
        let mut curr = prev.clone();
        assert_eq!(dirty_bounds(&prev, &curr, 4, 4), None);
        curr[5] = 0x445566; // (1, 1)
        curr[14] = 0x778899; // (2, 3)
        assert_eq!(dirty_bounds(&prev, &curr, 4, 4), Some((1, 1, 2, 3)));
    }

    #[test]
    fn rle_round_trips_solid_and_mixed_rectangles() {
        let mut pixels = vec![0x101112u32; 8 * 4];
        pixels[9] = 0xaa0011;
        pixels[10] = 0xbb0022;
        pixels[11] = 0xbb0022;
        pixels[12] = 0xbb0022;
        pixels[13] = 0xcc0033;

        let mut encoded = Vec::new();
        encode_rle_rect(&pixels, (8, 4), (1, 1, 6, 2), &mut encoded);
        let (cw, ch, rx, ry, rw, rh, decoded) = decode_rle_rect(&encoded);
        assert_eq!((cw, ch, rx, ry, rw, rh), (8, 4, 1, 1, 6, 2));

        let mut expected = Vec::new();
        for row in 1..3 {
            expected.extend_from_slice(&pixels[row * 8 + 1..row * 8 + 7]);
        }
        assert_eq!(decoded, expected);
    }
}
