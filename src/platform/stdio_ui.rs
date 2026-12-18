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
//! - `K <name>` — key (`Esc`, `Space`, `Left`, `Right`, `Up`, `Down`, `Home`,
//!   `End`, `F1`, `Plus`, `Minus`, `Enter`, `Tab`, `Backspace`, `Delete`,
//!   `Copy`, `Cut`, `SelectAll`, or `C:<single-char>`)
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

use std::io::{self, BufRead, BufWriter, Read, Write};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crate::platform::common::{ANIM_TICK_MS, LIVE_TICK_MS, copy_rect_pixels, dirty_bounds};
use crate::platform::sys;
use crate::ui::canvas::{Canvas, MAX_DIMENSION};
use crate::ui::{Key, MouseButton, UiApp, UiEvent, WindowCommand};

const FRAME_KIND_PIXELS: u8 = 1;
const FRAME_KIND_TITLE: u8 = 2;
const FRAME_KIND_CLIPBOARD: u8 = 3;
const FRAME_KIND_CLOSE: u8 = 4;

const MAX_INPUT_LINE_BYTES: usize = 256;
const INPUT_QUEUE_CAP: usize = 256;
const ACTIVE_TICK: Duration = Duration::from_millis(ANIM_TICK_MS as u64);
const IDLE_TICK: Duration = Duration::from_millis(LIVE_TICK_MS as u64);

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
    let mut close_sent = false;
    let mut published_minimum = min_size;

    if let Some(title) = app.take_title_update() {
        if write_frame(&mut writer, FRAME_KIND_TITLE, title.as_bytes()).is_err() {
            return Ok(app);
        }
    }

    while !stop.load(Ordering::Relaxed) && !app.wants_quit() {
        let wait = if dirty || app.needs_redraw() {
            Duration::ZERO
        } else if app.has_active_animation() || last_activity.elapsed() < Duration::from_secs(2) {
            ACTIVE_TICK
        } else {
            IDLE_TICK
        };

        match rx.recv_timeout(wait) {
            Ok(first) => {
                last_activity = Instant::now();
                // Drain burst pointer/resize events in one frame while coalescing
                // redundant MouseMove / Resize events to eliminate input lag.
                let mut pending_move: Option<(i32, i32)> = None;
                let mut pending_resize: Option<(u32, u32)> = None;
                dispatch_or_coalesce(
                    &mut app,
                    &mut canvas,
                    first,
                    &mut pending_move,
                    &mut pending_resize,
                    &mut dirty,
                );
                for _ in 0..128 {
                    if app.wants_quit() {
                        break;
                    }
                    match rx.try_recv() {
                        Ok(next) => dispatch_or_coalesce(
                            &mut app,
                            &mut canvas,
                            next,
                            &mut pending_move,
                            &mut pending_resize,
                            &mut dirty,
                        ),
                        Err(_) => break,
                    }
                }
                flush_coalesced(
                    &mut app,
                    &mut canvas,
                    &mut pending_move,
                    &mut pending_resize,
                    &mut dirty,
                );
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
                    close_sent = true;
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

        let current_minimum = app.minimum_window_size();
        if current_minimum != published_minimum {
            published_minimum = current_minimum;
            let nw = canvas.width().max(current_minimum.0).min(MAX_DIMENSION);
            let nh = canvas.height().max(current_minimum.1).min(MAX_DIMENSION);
            if (nw, nh) != (canvas.width(), canvas.height()) {
                canvas.resize(nw, nh);
                let _ = app.handle(UiEvent::Resize {
                    width: nw,
                    height: nh,
                });
                dirty = true;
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

            let full_frame = prev_size != (w, h) || prev_pixels.len() != pixels.len();
            let rect = if full_frame {
                Some((0, 0, w, h))
            } else {
                dirty_bounds(&prev_pixels, pixels, w, h)
            };

            if let Some(dirty_rect) = rect {
                encode_rle_rect(pixels, (w, h), dirty_rect, &mut payload_buf);
                if write_frame(&mut writer, FRAME_KIND_PIXELS, &payload_buf).is_err() {
                    break;
                }
                if full_frame {
                    prev_pixels.clear();
                    prev_pixels.extend_from_slice(pixels);
                    prev_size = (w, h);
                } else {
                    copy_rect_pixels(&mut prev_pixels, pixels, w, dirty_rect);
                }
            }

            app.after_draw(&canvas);
            dirty = false;
        } else {
            app.after_draw(&canvas);
        }
    }

    if !close_sent {
        let _ = write_frame(&mut writer, FRAME_KIND_CLOSE, &[]);
    }
    Ok(app)
}

fn dispatch_or_coalesce(
    app: &mut UiApp,
    canvas: &mut Canvas,
    event: UiEvent,
    pending_move: &mut Option<(i32, i32)>,
    pending_resize: &mut Option<(u32, u32)>,
    dirty: &mut bool,
) {
    match event {
        UiEvent::MouseMove { x, y } => {
            *pending_move = Some((x, y));
        }
        UiEvent::Resize { width, height } => {
            *pending_resize = Some((width, height));
        }
        other => {
            flush_coalesced(app, canvas, pending_move, pending_resize, dirty);
            apply_event(app, canvas, other, dirty);
        }
    }
}

fn flush_coalesced(
    app: &mut UiApp,
    canvas: &mut Canvas,
    pending_move: &mut Option<(i32, i32)>,
    pending_resize: &mut Option<(u32, u32)>,
    dirty: &mut bool,
) {
    if let Some((width, height)) = pending_resize.take() {
        apply_event(app, canvas, UiEvent::Resize { width, height }, dirty);
    }
    if let Some((x, y)) = pending_move.take() {
        apply_event(app, canvas, UiEvent::MouseMove { x, y }, dirty);
    }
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

/// Read one `\n`-terminated line without ever allocating more than `max_bytes + 1`
/// bytes. Returns `Ok(None)` on EOF, `Ok(Some(false))` if the line exceeded
/// `max_bytes` (its tail has been drained), or `Ok(Some(true))` when `buf` holds
/// a valid bounded line.
pub(crate) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<Option<bool>> {
    buf.clear();
    let limit = (max_bytes + 1) as u64;
    let n = reader.by_ref().take(limit).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() <= max_bytes {
        return Ok(Some(true));
    }
    // Overlong line: drain any remaining bytes up to the next newline without storing them.
    if buf.last() != Some(&b'\n') {
        loop {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                break;
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                reader.consume(pos + 1);
                break;
            }
            let len = available.len();
            reader.consume(len);
        }
    }
    buf.clear();
    Ok(Some(false))
}

fn read_stdin_loop(tx: mpsc::SyncSender<UiEvent>) {
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut buf = Vec::with_capacity(MAX_INPUT_LINE_BYTES + 1);
    loop {
        match read_bounded_line(&mut reader, &mut buf, MAX_INPUT_LINE_BYTES) {
            Ok(None) => {
                let _ = tx.send(UiEvent::Close);
                break;
            }
            Ok(Some(false)) => continue,
            Ok(Some(true)) => {
                let Ok(line) = std::str::from_utf8(&buf) else {
                    continue;
                };
                if let Some(event) = parse_input_line(line) {
                    let is_close = matches!(event, UiEvent::Close);
                    if tx.send(event).is_err() || is_close {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
}

/// Parse one ASCII stdin command into a [`UiEvent`]. Malformed lines return `None`.
pub(crate) fn parse_input_line(line: &str) -> Option<UiEvent> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split(' ');
    let op = parts.next()?;
    match op {
        "Q" => parts.next().is_none().then_some(UiEvent::Close),
        "F" => {
            let flag = parts.next()?;
            if parts.next().is_some() {
                return None;
            }
            match flag {
                "0" => Some(UiEvent::Focus(false)),
                "1" => Some(UiEvent::Focus(true)),
                _ => None,
            }
        }
        "R" => {
            let w: u32 = parts.next()?.parse().ok()?;
            let h: u32 = parts.next()?.parse().ok()?;
            if parts.next().is_some() || w == 0 || h == 0 {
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
            if parts.next().is_some() {
                return None;
            }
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
            if parts.next().is_some() {
                return None;
            }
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
            if parts.next().is_some() {
                return None;
            }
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
        "Home" => Some(Key::Home),
        "End" => Some(Key::End),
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
    let mut lit_buf = [0_u32; 128];
    let mut lit_len = 0_usize;

    let flush_literals = |lits: &[u32], len: &mut usize, dst: &mut Vec<u8>| {
        if *len == 0 {
            return;
        }
        dst.push(0x80 | ((*len - 1) as u8));
        for &px in &lits[..*len] {
            dst.push(((px >> 16) & 0xff) as u8);
            dst.push(((px >> 8) & 0xff) as u8);
            dst.push((px & 0xff) as u8);
        }
        *len = 0;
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
                flush_literals(&lit_buf, &mut lit_len, out);
                out.push((run - 1) as u8);
                out.push(((px >> 16) & 0xff) as u8);
                out.push(((px >> 8) & 0xff) as u8);
                out.push((px & 0xff) as u8);
                i += run;
            } else {
                lit_buf[lit_len] = px;
                lit_len += 1;
                if lit_len == 128 {
                    flush_literals(&lit_buf, &mut lit_len, out);
                }
                i += 1;
            }
        }
        flush_literals(&lit_buf, &mut lit_len, out);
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
        assert_eq!(
            parse_input_line("K Home\n"),
            Some(UiEvent::Key { key: Key::Home })
        );
        assert_eq!(
            parse_input_line("K End\n"),
            Some(UiEvent::Key { key: Key::End })
        );
        assert_eq!(parse_input_line("F 0\n"), Some(UiEvent::Focus(false)));
        assert_eq!(parse_input_line("F 1\n"), Some(UiEvent::Focus(true)));
        assert_eq!(parse_input_line("F 2\n"), None);
        assert_eq!(parse_input_line("Q\n"), Some(UiEvent::Close));
        assert_eq!(parse_input_line("Q extra\n"), None);
        assert_eq!(parse_input_line("R 0 100\n"), None);
        assert_eq!(parse_input_line("R 100 100 extra\n"), None);
        assert_eq!(parse_input_line("D 1 2 9\n"), None);
        assert_eq!(parse_input_line("K C:ab\n"), None);
        assert_eq!(parse_input_line("NOPE\n"), None);
    }

    #[test]
    fn read_bounded_line_caps_overlong_input_and_resyncs() {
        let mut stream = Vec::new();
        stream.extend(std::iter::repeat_n(b'A', 1024));
        stream.push(b'\n');
        stream.extend_from_slice(b"Q\n");
        let mut cursor = io::Cursor::new(stream);
        let mut buf = Vec::new();
        assert_eq!(
            read_bounded_line(&mut cursor, &mut buf, 64).unwrap(),
            Some(false)
        );
        assert!(buf.capacity() <= 128);
        assert_eq!(
            read_bounded_line(&mut cursor, &mut buf, 64).unwrap(),
            Some(true)
        );
        assert_eq!(&buf, b"Q\n");
        assert_eq!(read_bounded_line(&mut cursor, &mut buf, 64).unwrap(), None);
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
