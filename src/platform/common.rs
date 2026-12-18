//! Pure-safe helpers shared across platform backends (`x11`, `win32`, `sys`, `stdio_ui`).
//!
//! Kept outside the `unsafe` allowlist so all key decoders, coordinate parsers,
//! title/hostname sanitizers, dirty-rectangle scanners, and Windows time
//! converters stay under `#![deny(unsafe_code)]`.

use crate::ui::Key;

/// Maximum clipboard payload accepted on paste or published on copy (bytes).
pub(crate) const MAX_CLIPBOARD_BYTES: usize = 4096;

/// Event-loop cadence while a drag or fade animation is active.
pub(crate) const ANIM_TICK_MS: u32 = 16;

/// Event-loop cadence while at least one host tab is monitoring.
pub(crate) const LIVE_TICK_MS: u32 = 33;

/// Event-loop cadence while idle on the empty launcher.
pub(crate) const IDLE_TICK_MS: u32 = 100;

/// Translated platform key-press action shared by X11 and Win32.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyAction {
    /// Standard platform-neutral key event.
    Key(Key),
    /// Clipboard paste shortcut (`Ctrl+V`, `Ctrl+Shift+V`, or `Shift+Insert`).
    Paste,
}

/// Choose the event-loop poll/timer interval in milliseconds.
pub(crate) const fn adaptive_poll_ms(has_animation: bool, has_tabs: bool) -> u32 {
    if has_animation {
        ANIM_TICK_MS
    } else if has_tabs {
        LIVE_TICK_MS
    } else {
        IDLE_TICK_MS
    }
}

/// Build an ASCII-sanitized, bounded window title using `separator` between the
/// product name and the active target.
pub(crate) fn window_title(target: Option<&str>, separator: &str) -> String {
    const PRODUCT: &str = "MTRgraph";
    let Some(target) = target else {
        return PRODUCT.to_string();
    };
    let mut clean = String::with_capacity(target.len().min(80));
    for character in target.chars().take(80) {
        if character.is_ascii_graphic() || character == ' ' {
            clean.push(character);
        } else {
            clean.push('?');
        }
    }
    if clean.is_empty() {
        PRODUCT.to_string()
    } else {
        format!("{PRODUCT}{separator}{clean}")
    }
}

/// Clamp a client size up to the UI minimum without shrinking a dimension that
/// is already large enough.
pub(crate) fn clamped_client_size(width: u32, height: u32, minimum: (u32, u32)) -> (u32, u32) {
    (width.max(minimum.0), height.max(minimum.1))
}

/// Find the minimal bounding box `(x, y, w, h)` containing all pixels that
/// differ between `prev` and `curr`.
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
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;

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
        if min_x > 0 {
            let mut x = 0;
            while x < min_x && p_row[x] == c_row[x] {
                x += 1;
            }
            if x < min_x {
                min_x = x;
            }
        }
        if max_x + 1 < w {
            let mut rx = w - 1;
            while rx > max_x && p_row[rx] == c_row[rx] {
                rx -= 1;
            }
            if rx > max_x {
                max_x = rx;
            }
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

/// Copy only `(rx, ry, rw, rh)` from `src` into `dst` (same `width x height`).
pub(crate) fn copy_rect_pixels(
    dst: &mut [u32],
    src: &[u32],
    width: u32,
    rect: (u32, u32, u32, u32),
) {
    let stride = width as usize;
    let (rx, ry, rw, rh) = (
        rect.0 as usize,
        rect.1 as usize,
        rect.2 as usize,
        rect.3 as usize,
    );
    for row in ry..ry.saturating_add(rh) {
        let start = row.saturating_mul(stride).saturating_add(rx);
        let end = start.saturating_add(rw);
        if end <= src.len() && end <= dst.len() {
            dst[start..end].copy_from_slice(&src[start..end]);
        }
    }
}

/// Decode a NUL-terminated host-name buffer without panicking.
///
/// Invalid UTF-8 is replaced lossily, control characters are removed, and the
/// result is capped at 255 characters. Empty or all-control names become
/// `None`.
pub(crate) fn sanitize_hostname(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]);
    let cleaned: String = text
        .chars()
        .filter(|character| !character.is_control())
        .take(255)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

// ---------------------------------------------------------------------------
// X11 pure key translation
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub(crate) mod x11_keys {
    use std::ffi::{c_uint, c_ulong};

    use super::KeyAction;
    use crate::ui::Key;

    pub(crate) const SHIFT_MASK: c_uint = 1 << 0;
    pub(crate) const CONTROL_MASK: c_uint = 1 << 2;
    pub(crate) const MOD1_MASK: c_uint = 1 << 3;
    pub(crate) const MOD4_MASK: c_uint = 1 << 6;

    pub(crate) const KEY_ESCAPE: c_ulong = 0xff1b;
    pub(crate) const KEY_SPACE: c_ulong = 0x0020;
    pub(crate) const KEY_KP_SPACE: c_ulong = 0xff80;
    pub(crate) const KEY_HOME: c_ulong = 0xff50;
    pub(crate) const KEY_LEFT: c_ulong = 0xff51;
    pub(crate) const KEY_UP: c_ulong = 0xff52;
    pub(crate) const KEY_RIGHT: c_ulong = 0xff53;
    pub(crate) const KEY_DOWN: c_ulong = 0xff54;
    pub(crate) const KEY_END: c_ulong = 0xff57;
    pub(crate) const KEY_KP_HOME: c_ulong = 0xff95;
    pub(crate) const KEY_KP_LEFT: c_ulong = 0xff96;
    pub(crate) const KEY_KP_UP: c_ulong = 0xff97;
    pub(crate) const KEY_KP_RIGHT: c_ulong = 0xff98;
    pub(crate) const KEY_KP_DOWN: c_ulong = 0xff99;
    pub(crate) const KEY_KP_END: c_ulong = 0xff9c;
    pub(crate) const KEY_KP_INSERT: c_ulong = 0xff9e;
    pub(crate) const KEY_KP_DELETE: c_ulong = 0xff9f;
    pub(crate) const KEY_F1: c_ulong = 0xffbe;
    pub(crate) const KEY_BACKSPACE: c_ulong = 0xff08;
    pub(crate) const KEY_DELETE: c_ulong = 0xffff;
    pub(crate) const KEY_RETURN: c_ulong = 0xff0d;
    pub(crate) const KEY_KP_ENTER: c_ulong = 0xff8d;
    pub(crate) const KEY_TAB: c_ulong = 0xff09;
    pub(crate) const KEY_ISO_LEFT_TAB: c_ulong = 0xfe20;
    pub(crate) const KEY_KP_TAB: c_ulong = 0xff89;
    pub(crate) const KEY_PLUS: c_ulong = 0x002b;
    pub(crate) const KEY_MINUS: c_ulong = 0x002d;
    pub(crate) const KEY_KP_ADD: c_ulong = 0xffab;
    pub(crate) const KEY_KP_SUBTRACT: c_ulong = 0xffad;
    pub(crate) const KEY_INSERT: c_ulong = 0xff63;

    /// Translate an X keysym, `XLookupString` text, and modifier mask into a UI key action.
    pub(crate) fn keysym_to_action(
        keysym: c_ulong,
        text: &[u8],
        state: c_uint,
    ) -> Option<KeyAction> {
        let ctrl = (state & CONTROL_MASK) != 0;
        let shift = (state & SHIFT_MASK) != 0;
        let alt = (state & MOD1_MASK) != 0;
        let super_key = (state & MOD4_MASK) != 0;
        if super_key {
            return None;
        }
        if ctrl && !alt {
            return match keysym {
                0x61 | 0x41 => Some(KeyAction::Key(Key::SelectAll)), // Ctrl+A
                0x63 | 0x43 => Some(KeyAction::Key(Key::Copy)),      // Ctrl+C
                0x78 | 0x58 => Some(KeyAction::Key(Key::Cut)),       // Ctrl+X
                0x76 | 0x56 => Some(KeyAction::Paste),               // Ctrl+V
                KEY_INSERT | KEY_KP_INSERT if !shift => Some(KeyAction::Key(Key::Copy)),
                _ => None,
            };
        }
        if shift && !ctrl && !alt {
            return match keysym {
                KEY_INSERT | KEY_KP_INSERT => Some(KeyAction::Paste), // Shift+Insert
                KEY_DELETE | KEY_KP_DELETE => Some(KeyAction::Key(Key::Cut)), // Shift+Delete
                _ => keysym_to_key(keysym, text).map(KeyAction::Key),
            };
        }
        if alt {
            return None;
        }
        keysym_to_key(keysym, text).map(KeyAction::Key)
    }

    /// Translate an X keysym plus `XLookupString` text into the platform-neutral key set.
    pub(crate) fn keysym_to_key(keysym: c_ulong, text: &[u8]) -> Option<Key> {
        match keysym {
            KEY_ESCAPE => return Some(Key::Escape),
            KEY_SPACE | KEY_KP_SPACE => return Some(Key::Space),
            KEY_HOME | KEY_KP_HOME => return Some(Key::Home),
            KEY_END | KEY_KP_END => return Some(Key::End),
            KEY_LEFT | KEY_KP_LEFT => return Some(Key::Left),
            KEY_RIGHT | KEY_KP_RIGHT => return Some(Key::Right),
            KEY_UP | KEY_KP_UP => return Some(Key::Up),
            KEY_DOWN | KEY_KP_DOWN => return Some(Key::Down),
            KEY_F1 => return Some(Key::F1),
            KEY_BACKSPACE => return Some(Key::Backspace),
            KEY_DELETE | KEY_KP_DELETE => return Some(Key::Delete),
            KEY_RETURN | KEY_KP_ENTER => return Some(Key::Enter),
            KEY_TAB | KEY_ISO_LEFT_TAB | KEY_KP_TAB => return Some(Key::Tab),
            KEY_PLUS | KEY_KP_ADD => return Some(Key::Plus),
            KEY_MINUS | KEY_KP_SUBTRACT => return Some(Key::Minus),
            _ => {}
        }

        let byte = text.iter().copied().find(|byte| *byte != 0).or_else(|| {
            // Printable ASCII keysyms for keys without a text translation.
            (0x20..=0x7e).contains(&keysym).then_some(keysym as u8)
        })?;
        // Filter ASCII controls and Latin-1 C1 controls (0x80..=0x9f).
        if byte.is_ascii_control() || (0x80..=0x9f).contains(&byte) {
            return None;
        }
        match byte {
            b'+' => Some(Key::Plus),
            b'-' => Some(Key::Minus),
            _ => Some(Key::Char(char::from(byte))),
        }
    }

    /// Encode UTF-8 clipboard text as bounded Latin-1 for legacy `XA_STRING` requests.
    pub(crate) fn encode_latin1_bounded(text: &str, max_bytes: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len().min(max_bytes));
        for ch in text.chars() {
            if out.len() >= max_bytes {
                break;
            }
            let code = ch as u32;
            out.push(if code <= 0xff { code as u8 } else { b'?' });
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Win32 pure message decoders and time conversion
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "windows", test))]
pub(crate) mod win32_decode {
    use super::KeyAction;
    use crate::timefmt::CivilTime;
    use crate::ui::Key;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct WinFileTime {
        pub(crate) low: u32,
        pub(crate) high: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct WinSystemTime {
        pub(crate) year: u16,
        pub(crate) month: u16,
        pub(crate) day_of_week: u16,
        pub(crate) day: u16,
        pub(crate) hour: u16,
        pub(crate) minute: u16,
        pub(crate) second: u16,
        pub(crate) milliseconds: u16,
    }

    /// Convert Unix milliseconds to a Windows `FILETIME` (100 ns units since 1601-01-01).
    pub(crate) fn unix_ms_to_filetime(unix_ms: u64) -> Option<WinFileTime> {
        const EPOCH_OFFSET_100NS: u128 = 116_444_736_000_000_000;
        let total = u128::from(unix_ms)
            .checked_mul(10_000)?
            .checked_add(EPOCH_OFFSET_100NS)?;
        let total = u64::try_from(total).ok()?;
        Some(WinFileTime {
            low: total as u32,
            high: (total >> 32) as u32,
        })
    }

    /// Validate a Windows `SYSTEMTIME` and convert it to [`CivilTime`].
    pub(crate) fn civil_from_win_system_time(time: WinSystemTime) -> Option<CivilTime> {
        if !(1..=12).contains(&time.month)
            || !(1..=31).contains(&time.day)
            || time.hour > 23
            || time.minute > 59
            || time.second > 59
            || time.day_of_week > 6
        {
            return None;
        }
        Some(CivilTime {
            year: i32::from(time.year),
            month: u32::from(time.month),
            day: u32::from(time.day),
            hour: u32::from(time.hour),
            minute: u32::from(time.minute),
            second: u32::from(time.second),
            weekday: time.day_of_week as u8,
        })
    }

    /// Extract the signed low 16-bit word of a message coordinate pair.
    pub(crate) fn x_from_lparam(lparam: isize) -> i32 {
        (lparam as u16) as i16 as i32
    }

    /// Extract the signed high 16-bit word of a message coordinate pair.
    pub(crate) fn y_from_lparam(lparam: isize) -> i32 {
        ((lparam as u64 >> 16) as u16) as i16 as i32
    }

    /// Extract the unsigned client dimensions from `WM_SIZE`'s `lParam`.
    pub(crate) fn client_size_from_lparam(lparam: isize) -> (u32, u32) {
        let packed = lparam as u32;
        (packed & 0xffff, (packed >> 16) & 0xffff)
    }

    /// Extract the signed wheel delta from `WM_MOUSEWHEEL`'s `wParam`.
    pub(crate) fn wheel_delta(wparam: usize) -> i32 {
        ((wparam >> 16) as u16) as i16 as i32
    }

    /// Convert the UI's scale-aware minimum client size to `i32` track bounds.
    pub(crate) fn minimum_track_size((width, height): (u32, u32)) -> (i32, i32) {
        (
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
        )
    }

    /// Map a Windows virtual-key code plus modifier state to a UI key action.
    ///
    /// Modifier shortcuts require `ctrl && !alt` so AltGr combinations on
    /// international keyboard layouts pass through to `WM_CHAR` untouched.
    pub(crate) fn vk_to_action(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<KeyAction> {
        if ctrl && !alt {
            return match vk {
                0x41 => Some(KeyAction::Key(Key::SelectAll)), // Ctrl+A
                0x43 => Some(KeyAction::Key(Key::Copy)),      // Ctrl+C
                0x58 => Some(KeyAction::Key(Key::Cut)),       // Ctrl+X
                0x56 => Some(KeyAction::Paste),               // Ctrl+V
                0x2d if !shift => Some(KeyAction::Key(Key::Copy)), // Ctrl+Insert
                _ => None,
            };
        }
        if shift && !ctrl && !alt {
            return match vk {
                0x2d => Some(KeyAction::Paste),         // Shift+Insert
                0x2e => Some(KeyAction::Key(Key::Cut)), // Shift+Delete
                _ => vk_to_key(vk).map(KeyAction::Key),
            };
        }
        if alt {
            return None;
        }
        vk_to_key(vk).map(KeyAction::Key)
    }

    /// Map a Windows virtual-key code to the platform-neutral key set.
    pub(crate) fn vk_to_key(vk: u32) -> Option<Key> {
        let key = match vk {
            0x1b => Key::Escape,
            0x20 => Key::Space,
            0x23 => Key::End,
            0x24 => Key::Home,
            0x25 => Key::Left,
            0x26 => Key::Up,
            0x27 => Key::Right,
            0x28 => Key::Down,
            0x70 => Key::F1,
            0x0d => Key::Enter,
            0x09 => Key::Tab,
            0x08 => Key::Backspace,
            0x2e => Key::Delete,
            _ => return None,
        };
        Some(key)
    }

    /// Map a `WM_CHAR` code point to a printable ASCII key (excluding Space).
    pub(crate) fn char_from_wparam(wparam: usize) -> Option<Key> {
        match wparam {
            0x21..=0x7e => Some(Key::Char(char::from(wparam as u8))),
            _ => None,
        }
    }

    /// Encode a Rust string as a NUL-terminated UTF-16 buffer.
    pub(crate) fn to_wide(text: &str) -> Vec<u16> {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0);
        wide
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_titles_sanitize_controls_and_non_ascii() {
        assert_eq!(window_title(None, " - "), "MTRgraph");
        assert_eq!(window_title(Some(""), " - "), "MTRgraph");
        assert_eq!(
            window_title(Some("example.com"), " - "),
            "MTRgraph - example.com"
        );
        assert_eq!(
            window_title(Some("example.com"), " \u{2014} "),
            "MTRgraph \u{2014} example.com"
        );
        assert_eq!(
            window_title(Some("bad\u{0007}\u{00e9}name"), " - "),
            "MTRgraph - bad??name"
        );
        let long = "a".repeat(200);
        let title = window_title(Some(&long), " - ");
        assert!(title.chars().count() <= "MTRgraph - ".chars().count() + 80);
        assert!(title.is_ascii());
    }

    #[test]
    fn client_size_clamps_only_undersized_dimensions() {
        assert_eq!(clamped_client_size(700, 500, (900, 600)), (900, 600));
        assert_eq!(clamped_client_size(1000, 500, (900, 600)), (1000, 600));
        assert_eq!(clamped_client_size(700, 700, (900, 600)), (900, 700));
        assert_eq!(clamped_client_size(900, 600, (900, 600)), (900, 600));
    }

    #[test]
    fn dirty_bounds_and_partial_copy_match_changed_region() {
        let mut prev = vec![0x112233u32; 16];
        let mut curr = prev.clone();
        assert_eq!(dirty_bounds(&prev, &curr, 4, 4), None);
        curr[5] = 0x445566; // (1, 1)
        curr[14] = 0x778899; // (2, 3)
        let rect = dirty_bounds(&prev, &curr, 4, 4).expect("dirty rect");
        assert_eq!(rect, (1, 1, 2, 3));
        copy_rect_pixels(&mut prev, &curr, 4, rect);
        assert_eq!(prev, curr);
    }

    #[test]
    fn hostname_sanitizer_is_bounded_and_control_free() {
        assert_eq!(
            sanitize_hostname(b"host.example\0rest"),
            Some("host.example".to_string())
        );
        assert_eq!(sanitize_hostname(b"a\x07b\0"), Some("ab".to_string()));
        assert_eq!(sanitize_hostname(b"\0"), None);
        assert_eq!(sanitize_hostname(b"\x01\0"), None);
        let long = vec![b'a'; 300];
        let sanitized = sanitize_hostname(&long).expect("non-empty");
        assert_eq!(sanitized.chars().count(), 255);
        let invalid = sanitize_hostname(&[0xFF, b'a', 0]).expect("lossy");
        assert!(!invalid.chars().any(char::is_control));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn x11_keysym_mapping_covers_navigation_numpad_and_modifiers() {
        use x11_keys::*;
        let cases = [
            (KEY_ESCAPE, Key::Escape),
            (KEY_SPACE, Key::Space),
            (KEY_KP_SPACE, Key::Space),
            (KEY_HOME, Key::Home),
            (KEY_KP_HOME, Key::Home),
            (KEY_END, Key::End),
            (KEY_KP_END, Key::End),
            (KEY_LEFT, Key::Left),
            (KEY_KP_LEFT, Key::Left),
            (KEY_RIGHT, Key::Right),
            (KEY_KP_RIGHT, Key::Right),
            (KEY_UP, Key::Up),
            (KEY_KP_UP, Key::Up),
            (KEY_DOWN, Key::Down),
            (KEY_KP_DOWN, Key::Down),
            (KEY_F1, Key::F1),
            (KEY_BACKSPACE, Key::Backspace),
            (KEY_DELETE, Key::Delete),
            (KEY_KP_DELETE, Key::Delete),
            (KEY_RETURN, Key::Enter),
            (KEY_KP_ENTER, Key::Enter),
            (KEY_TAB, Key::Tab),
            (KEY_ISO_LEFT_TAB, Key::Tab),
            (KEY_KP_TAB, Key::Tab),
            (KEY_PLUS, Key::Plus),
            (KEY_KP_ADD, Key::Plus),
            (KEY_MINUS, Key::Minus),
            (KEY_KP_SUBTRACT, Key::Minus),
        ];
        for (keysym, expected) in cases {
            assert_eq!(keysym_to_key(keysym, &[]), Some(expected));
        }
        assert_eq!(keysym_to_key(0x61, b"a"), Some(Key::Char('a')));
        assert_eq!(keysym_to_key(0x00, &[0x85]), None, "C1 control filtered");
        assert_eq!(
            keysym_to_action(0x61, b"a", MOD4_MASK),
            None,
            "Super ignored"
        );
        assert_eq!(
            keysym_to_action(0x76, b"\x16", CONTROL_MASK),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            keysym_to_action(KEY_INSERT, &[], SHIFT_MASK),
            Some(KeyAction::Paste)
        );
        assert_eq!(
            keysym_to_action(0x63, b"\x03", CONTROL_MASK),
            Some(KeyAction::Key(Key::Copy))
        );
        assert_eq!(keysym_to_action(0x76, &[], CONTROL_MASK | MOD1_MASK), None);
        assert_eq!(encode_latin1_bounded("café—ok", 16), b"caf\xe9?ok");
    }

    #[test]
    fn win32_decoders_and_time_converters_work() {
        use win32_decode::*;
        let epoch = unix_ms_to_filetime(0).expect("epoch");
        assert_eq!((epoch.high, epoch.low), (0x019D_B1DE, 0xD53E_8000));
        assert!(unix_ms_to_filetime(u64::MAX).is_none());

        let time = WinSystemTime {
            year: 2026,
            month: 11,
            day_of_week: 1,
            day: 30,
            hour: 21,
            minute: 5,
            second: 7,
            milliseconds: 999,
        };
        let civil = civil_from_win_system_time(time).expect("valid");
        assert_eq!(
            (civil.year, civil.month, civil.day, civil.hour),
            (2026, 11, 30, 21)
        );
        assert!(civil_from_win_system_time(WinSystemTime { month: 13, ..time }).is_none());

        assert_eq!(vk_to_key(0x24), Some(Key::Home));
        assert_eq!(vk_to_key(0x23), Some(Key::End));
        assert_eq!(
            vk_to_action(0x56, true, false, false),
            Some(KeyAction::Paste)
        );
        assert_eq!(vk_to_action(0x56, true, false, true), None, "AltGr ignored");
        assert_eq!(char_from_wparam(0x20), None);
        assert_eq!(char_from_wparam(0x61), Some(Key::Char('a')));
        let lparam = ((7_u32 << 16) | 0xFFFB) as isize;
        assert_eq!((x_from_lparam(lparam), y_from_lparam(lparam)), (-5, 7));
        assert_eq!(
            client_size_from_lparam(((600_u32 << 16) | 900) as isize),
            (900, 600)
        );
        assert_eq!(wheel_delta((0xFF88_u32 as usize) << 16), -120);
        assert_eq!(minimum_track_size((900, 640)), (900, 640));
        assert_eq!(minimum_track_size((u32::MAX, 640)), (i32::MAX, 640));
        assert_eq!(to_wide("ab"), vec![b'a' as u16, b'b' as u16, 0]);
    }
}
