//! Keyboard, text-entry, and clipboard paste event handlers for [`UiApp`].

use crate::i18n;
use crate::ui::font;
use crate::ui::header::{Control, StatusKind};
use crate::ui::layout::hop_visible_count;
use crate::ui::settings::{IP_VERSION_OPTIONS, LANGUAGE_OPTIONS};
use crate::ui::tab_state::set_tab_end;
use crate::ui::table;
use crate::ui::{Key, MAX_TABS, UiApp};

/// Shared editing handler for short ASCII-digit inline fields (packet size,
/// DSCP, and font size). Returns `Some(redraw)` if the key was handled.
fn handle_numeric_key(
    buf: &mut String,
    selected: &mut bool,
    max_len: usize,
    key: Key,
    clipboard: &mut Option<String>,
) -> Option<bool> {
    match key {
        Key::SelectAll => {
            let changed = !buf.is_empty() && !*selected;
            if changed {
                *selected = true;
            }
            Some(changed)
        }
        Key::Backspace | Key::Delete => {
            if *selected {
                buf.clear();
                *selected = false;
            } else {
                buf.pop();
            }
            Some(true)
        }
        Key::Copy => {
            if !buf.is_empty() {
                *clipboard = Some(buf.clone());
            }
            Some(false)
        }
        Key::Cut => {
            if !buf.is_empty() {
                *clipboard = Some(buf.clone());
                buf.clear();
                *selected = false;
                Some(true)
            } else {
                Some(false)
            }
        }
        Key::Left | Key::Right | Key::Home | Key::End => {
            if *selected {
                *selected = false;
                Some(true)
            } else {
                Some(false)
            }
        }
        Key::Char(ch) if ch.is_ascii_digit() => {
            if *selected || buf.len() >= max_len {
                buf.clear();
                *selected = false;
            }
            buf.push(ch);
            Some(true)
        }
        _ => None,
    }
}

impl UiApp {
    /// Whether a clipboard paste would currently target an editable text field.
    pub fn accepts_paste(&self) -> bool {
        if self.settings_open {
            return self.font_input_active && !self.ip_menu_open && !self.language_menu_open;
        }
        if self.help_open {
            return false;
        }
        self.size_input_active
            || self.dscp_input_active
            || self.input_active
            || (self.active.is_none() && self.factory.is_some())
    }

    /// Paste plain text from the OS clipboard into the currently active input
    /// field (or auto-focused launcher host field).
    pub fn paste(&mut self, text: &str) -> bool {
        if self.settings_open {
            if self.font_input_active && !self.ip_menu_open && !self.language_menu_open {
                let trimmed = text.trim();
                if !trimmed.is_empty()
                    && trimmed.len() <= 2
                    && trimmed.chars().all(|ch| ch.is_ascii_digit())
                {
                    self.font_input.clear();
                    self.font_input.push_str(trimmed);
                    self.font_input_selected = false;
                    if let Ok(parsed) = self.font_input.parse::<u32>() {
                        if (font::MIN_FONT_PX..=font::MAX_FONT_PX).contains(&parsed) {
                            self.font_px = parsed;
                            self.apply_display_settings();
                            return true;
                        }
                    }
                    self.needs_redraw = true;
                    return true;
                }
            }
            return false;
        }
        if self.help_open {
            return false;
        }
        if self.size_input_active {
            let trimmed = text.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 4
                && trimmed.chars().all(|ch| ch.is_ascii_digit())
            {
                self.size_input.clear();
                self.size_input.push_str(trimmed);
                self.size_input_selected = false;
                self.needs_redraw = true;
                return true;
            }
            return false;
        }
        if self.dscp_input_active {
            let trimmed = text.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 2
                && trimmed.chars().all(|ch| ch.is_ascii_digit())
            {
                self.dscp_input.clear();
                self.dscp_input.push_str(trimmed);
                self.dscp_input_selected = false;
                self.needs_redraw = true;
                return true;
            }
            return false;
        }
        if self.input_active || (self.active.is_none() && self.factory.is_some()) {
            if self.factory.is_none() {
                return false;
            }
            if !self.input_active {
                self.input_active = true;
                self.input_cursor = self.input.len();
            }
            return self.paste_host_input(text);
        }
        false
    }

    pub(super) fn on_key(&mut self, key: Key) -> bool {
        if matches!(key, Key::Up | Key::Down)
            && !self.help_open
            && !self.settings_open
            && !self.size_input_active
            && !self.dscp_input_active
            && self.active.is_some()
        {
            return self.move_hop_focus(if key == Key::Up { -1 } else { 1 });
        }
        if self.settings_open {
            return self.on_settings_key(key);
        }
        if self.help_open {
            return match key {
                Key::F1 | Key::Escape => {
                    self.help_open = false;
                    self.needs_redraw = true;
                    true
                }
                _ => false,
            };
        }
        if self.size_input_active {
            return match key {
                Key::Escape => {
                    self.size_input_active = false;
                    self.size_input_selected = false;
                    self.needs_redraw = true;
                    true
                }
                Key::Enter => {
                    self.commit_size_input();
                    true
                }
                other => {
                    if let Some(redraw) = handle_numeric_key(
                        &mut self.size_input,
                        &mut self.size_input_selected,
                        4,
                        other,
                        &mut self.clipboard_pending,
                    ) {
                        if redraw {
                            self.needs_redraw = true;
                        }
                        redraw
                    } else {
                        false
                    }
                }
            };
        }
        if self.dscp_input_active {
            return match key {
                Key::Escape => {
                    self.dscp_input_active = false;
                    self.dscp_input_selected = false;
                    self.needs_redraw = true;
                    true
                }
                Key::Enter => {
                    self.commit_dscp_input();
                    true
                }
                other => {
                    if let Some(redraw) = handle_numeric_key(
                        &mut self.dscp_input,
                        &mut self.dscp_input_selected,
                        2,
                        other,
                        &mut self.clipboard_pending,
                    ) {
                        if redraw {
                            self.needs_redraw = true;
                        }
                        redraw
                    } else {
                        false
                    }
                }
            };
        }
        if self.input_active {
            if key == Key::F1 {
                return self.toggle_help();
            }
            return self.on_input_key(key);
        }
        if self.active.is_none() {
            return match key {
                Key::Escape => {
                    self.wants_quit = true;
                    false
                }
                Key::F1 => self.toggle_help(),
                Key::Char(character) if self.factory.is_some() => {
                    self.input_active = true;
                    self.input_cursor = self.input.len();
                    self.push_input_char(character)
                }
                Key::Minus if self.factory.is_some() => {
                    self.input_active = true;
                    self.input_cursor = self.input.len();
                    self.push_input_char('-')
                }
                Key::Plus if self.factory.is_some() => {
                    self.input_active = true;
                    self.input_cursor = self.input.len();
                    self.push_input_char('+')
                }
                Key::Enter if self.factory.is_some() => self.focus_input(),
                Key::SelectAll if self.factory.is_some() && !self.input.is_empty() => {
                    self.input_active = true;
                    self.input_cursor = self.input.len();
                    self.on_input_key(Key::SelectAll)
                }
                _ => false,
            };
        }
        match key {
            Key::Escape => {
                self.wants_quit = true;
                false
            }
            Key::Space | Key::Char(' ') => self.activate(Control::Pause),
            Key::F1 => self.toggle_help(),
            Key::Left => {
                let step = self
                    .active_tab()
                    .map_or(1000, |tab| (tab.view_span_ms / 10).max(1000) as i64);
                self.pan(-step);
                true
            }
            Key::Right => {
                let step = self
                    .active_tab()
                    .map_or(1000, |tab| (tab.view_span_ms / 10).max(1000) as i64);
                self.pan(step);
                true
            }
            Key::Tab => self.select_next_row(),
            Key::Char(ch) => match ch.to_ascii_lowercase() {
                'r' => self.reset_graphs(),
                '1' => self.activate(Control::Span1m),
                '2' => self.activate(Control::Span5m),
                '3' => self.activate(Control::Span1h),
                '4' => self.activate(Control::Span6h),
                '5' => self.activate(Control::Span24h),
                '6' => self.activate(Control::Span7d),
                't' => {
                    self.theme = self.theme.toggled();
                    self.needs_redraw = true;
                    self.mark_state_dirty();
                    true
                }
                'w' => match self.active {
                    Some(index) => self.close_tab(index),
                    None => false,
                },
                '+' | '=' => self.step_interval(1),
                '-' | '_' => self.step_interval(-1),
                ' ' => self.activate(Control::Pause),
                _ => false,
            },
            Key::Plus => self.step_interval(1),
            Key::Minus => self.step_interval(-1),
            Key::Enter => self.focus_input(),
            Key::Backspace
            | Key::Delete
            | Key::Home
            | Key::End
            | Key::Up
            | Key::Down
            | Key::Copy
            | Key::Cut
            | Key::SelectAll => false,
        }
    }

    fn on_settings_key(&mut self, key: Key) -> bool {
        if self.ip_menu_open {
            match key {
                Key::Escape => {
                    self.ip_menu_open = false;
                    self.needs_redraw = true;
                    return true;
                }
                Key::Up => {
                    let count = IP_VERSION_OPTIONS.len();
                    self.ip_menu_index = (self.ip_menu_index + count - 1) % count;
                    self.needs_redraw = true;
                    return true;
                }
                Key::Down => {
                    let count = IP_VERSION_OPTIONS.len();
                    self.ip_menu_index = (self.ip_menu_index + 1) % count;
                    self.needs_redraw = true;
                    return true;
                }
                Key::Enter | Key::Space => {
                    if let Some(version) = IP_VERSION_OPTIONS.get(self.ip_menu_index).copied() {
                        self.ip_menu_open = false;
                        self.set_ip_version(version);
                    } else {
                        self.ip_menu_open = false;
                        self.needs_redraw = true;
                    }
                    return true;
                }
                _ => {
                    self.ip_menu_open = false;
                    self.needs_redraw = true;
                }
            }
        }
        if self.language_menu_open {
            match key {
                Key::Escape => {
                    self.language_menu_open = false;
                    self.needs_redraw = true;
                    return true;
                }
                Key::Up | Key::Down => {
                    self.language_menu_index = 1_usize.saturating_sub(self.language_menu_index);
                    self.needs_redraw = true;
                    return true;
                }
                Key::Enter | Key::Space => {
                    if let Some(lang) = LANGUAGE_OPTIONS.get(self.language_menu_index).copied() {
                        self.lang = lang;
                        self.mark_state_dirty();
                    }
                    self.language_menu_open = false;
                    self.needs_redraw = true;
                    return true;
                }
                _ => {
                    self.language_menu_open = false;
                    self.needs_redraw = true;
                }
            }
        }
        match key {
            Key::Escape => {
                // Cancel any uncommitted font-size edit rather than applying it.
                self.font_input = self.font_px.to_string();
                self.font_input_active = false;
                self.font_input_selected = false;
                self.settings_open = false;
                self.ip_menu_open = false;
                self.language_menu_open = false;
                self.needs_redraw = true;
                true
            }
            Key::Enter if self.font_input_active => {
                self.commit_font_input();
                true
            }
            other if self.font_input_active => {
                if let Some(redraw) = handle_numeric_key(
                    &mut self.font_input,
                    &mut self.font_input_selected,
                    2,
                    other,
                    &mut self.clipboard_pending,
                ) {
                    if redraw {
                        self.needs_redraw = true;
                    }
                    redraw
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn escape_input(&mut self) -> bool {
        self.input.clear();
        self.input_cursor = 0;
        self.input_selected = false;
        self.input_error = None;
        if !self.tabs.is_empty() {
            self.input_active = false;
        }
        self.needs_redraw = true;
        true
    }

    fn on_input_key(&mut self, key: Key) -> bool {
        let pos = self.input_cursor.min(self.input.len());
        match key {
            Key::Escape => self.escape_input(),
            Key::Enter => self.submit_input(),
            Key::Backspace => {
                if self.input_selected {
                    self.input.clear();
                    self.input_cursor = 0;
                    self.input_selected = false;
                    self.input_error = None;
                    self.needs_redraw = true;
                    return true;
                }
                if pos > 0 {
                    let prev = self.input[..pos]
                        .char_indices()
                        .next_back()
                        .map_or(0, |(idx, _)| idx);
                    self.input.remove(prev);
                    self.input_cursor = prev;
                    self.input_error = None;
                }
                self.needs_redraw = true;
                true
            }
            Key::Delete => {
                if self.input_selected {
                    self.input.clear();
                    self.input_cursor = 0;
                    self.input_selected = false;
                    self.input_error = None;
                    self.needs_redraw = true;
                    return true;
                }
                if pos < self.input.len() && self.input.is_char_boundary(pos) {
                    self.input.remove(pos);
                    self.input_cursor = pos;
                    self.input_error = None;
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            Key::Copy => {
                if self.input_selected && !self.input.is_empty() {
                    self.clipboard_pending = Some(self.input.clone());
                    false
                } else {
                    self.escape_input()
                }
            }
            Key::Cut => {
                if self.input_selected && !self.input.is_empty() {
                    self.clipboard_pending = Some(self.input.clone());
                    self.input.clear();
                    self.input_cursor = 0;
                    self.input_selected = false;
                    self.input_error = None;
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            Key::SelectAll => {
                if !self.input.is_empty() && !self.input_selected {
                    self.input_selected = true;
                    self.input_cursor = self.input.len();
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            Key::Left => {
                if self.input_selected {
                    self.input_selected = false;
                    self.input_cursor = 0;
                    self.needs_redraw = true;
                    true
                } else if pos > 0 {
                    let prev = self.input[..pos]
                        .char_indices()
                        .next_back()
                        .map_or(0, |(idx, _)| idx);
                    self.input_cursor = prev;
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            Key::Right => {
                if self.input_selected {
                    self.input_selected = false;
                    self.input_cursor = self.input.len();
                    self.needs_redraw = true;
                    true
                } else if pos < self.input.len() {
                    let next = self.input[pos..]
                        .chars()
                        .next()
                        .map_or(self.input.len(), |ch| pos + ch.len_utf8());
                    self.input_cursor = next.min(self.input.len());
                    self.needs_redraw = true;
                    true
                } else {
                    false
                }
            }
            Key::Home => {
                let changed = self.input_selected || pos != 0;
                self.input_selected = false;
                self.input_cursor = 0;
                if changed {
                    self.needs_redraw = true;
                }
                changed
            }
            Key::End => {
                let end = self.input.len();
                let changed = self.input_selected || pos != end;
                self.input_selected = false;
                self.input_cursor = end;
                if changed {
                    self.needs_redraw = true;
                }
                changed
            }
            Key::Char(character) => self.push_input_char(character),
            Key::Space => self.push_input_char(' '),
            Key::Minus => self.push_input_char('-'),
            Key::Plus => self.push_input_char('+'),
            _ => false,
        }
    }

    fn paste_host_input(&mut self, text: &str) -> bool {
        if self.factory.is_none() {
            return false;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        for character in trimmed.chars() {
            if !character.is_ascii() {
                self.set_input_error(i18n::INPUT_ASCII_ONLY.get(self.lang));
                return true;
            }
            if character.is_ascii_whitespace() || character.is_ascii_control() {
                self.set_input_error(i18n::INPUT_NO_SPACES.get(self.lang));
                return true;
            }
            if !character.is_ascii_alphanumeric() && !matches!(character, '.' | '-' | '_' | ':') {
                self.set_input_error(i18n::INPUT_CHARSET.get(self.lang));
                return true;
            }
        }
        let base_len = if self.input_selected {
            0
        } else {
            self.input.len()
        };
        if base_len.saturating_add(trimmed.len()) > crate::config::MAX_TARGET_LEN {
            self.set_input_error(i18n::INPUT_TOO_LONG.get(self.lang));
            return true;
        }
        if self.input_selected {
            self.input.clear();
            self.input_cursor = 0;
            self.input_selected = false;
        }
        let pos = self.input_cursor.min(self.input.len());
        self.input.insert_str(pos, trimmed);
        self.input_cursor = pos + trimmed.len();
        self.input_error = None;
        self.needs_redraw = true;
        true
    }

    fn push_input_char(&mut self, character: char) -> bool {
        if self.factory.is_none() {
            return false;
        }
        if !character.is_ascii() {
            self.set_input_error(i18n::INPUT_ASCII_ONLY.get(self.lang));
            return true;
        }
        if character.is_ascii_whitespace() || character.is_ascii_control() {
            self.set_input_error(i18n::INPUT_NO_SPACES.get(self.lang));
            return true;
        }
        if !character.is_ascii_alphanumeric() && !matches!(character, '.' | '-' | '_' | ':') {
            self.set_input_error(i18n::INPUT_CHARSET.get(self.lang));
            return true;
        }
        let base_len = if self.input_selected {
            0
        } else {
            self.input.len()
        };
        if base_len >= crate::config::MAX_TARGET_LEN {
            self.set_input_error(i18n::INPUT_TOO_LONG.get(self.lang));
            return true;
        }
        if self.input_selected {
            self.input.clear();
            self.input_cursor = 0;
            self.input_selected = false;
        }
        let pos = self.input_cursor.min(self.input.len());
        self.input.insert(pos, character);
        self.input_cursor = pos + 1;
        self.input_error = None;
        self.needs_redraw = true;
        true
    }

    pub(super) fn set_input_error(&mut self, message: &str) {
        let message = message.to_string();
        self.set_status(message.clone(), StatusKind::Error);
        self.input_error = Some(message);
        self.needs_redraw = true;
    }

    pub(super) fn focus_input(&mut self) -> bool {
        if self.factory.is_none() {
            self.set_input_error(i18n::INPUT_FACTORY_MISSING.get(self.lang));
            return true;
        }
        if self.tabs.len() >= MAX_TABS {
            self.set_input_error(i18n::TAB_LIMIT.get(self.lang));
            return true;
        }
        self.input_active = true;
        self.input_cursor = self.input.len();
        self.input_selected = false;
        self.input_error = None;
        self.needs_redraw = true;
        true
    }

    fn pan(&mut self, delta: i64) {
        if let Some(tab) = self.active_tab_mut() {
            let end = i64::try_from(tab.view_end_ms)
                .unwrap_or(i64::MAX)
                .saturating_add(delta);
            set_tab_end(tab, end.max(0) as u64);
        }
        self.needs_redraw = true;
    }

    fn move_hop_focus(&mut self, direction: i32) -> bool {
        let layout = self.layout;
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let count = tab.snapshot.hops.len();
        if count == 0 {
            return false;
        }
        let next = match tab.selected_hop {
            Some(current) if direction < 0 => current.saturating_sub(1),
            Some(current) => (current + 1).min(count - 1),
            None if direction < 0 => count - 1,
            None => 0,
        };
        tab.selected_hop = Some(next);
        tab.selected_row = Some(next);
        tab.auto_select_last = false;
        tab.pending_selection = None;

        let row = table::table_row_for_hop(&layout, &tab.snapshot, next);
        let visible_rows = table::table_visible_rows(&layout).max(1);
        if row < tab.table_offset {
            tab.table_offset = row;
        } else if row >= tab.table_offset + visible_rows {
            tab.table_offset = row + 1 - visible_rows;
        }

        let visible_hops = hop_visible_count(&layout, count).max(1);
        if next < tab.hop_offset {
            tab.hop_offset = next;
        } else if next >= tab.hop_offset + visible_hops {
            tab.hop_offset = next + 1 - visible_hops;
        }
        self.mark_state_dirty();
        self.needs_redraw = true;
        true
    }

    fn select_next_row(&mut self) -> bool {
        let layout = self.layout;
        let Some(tab) = self.active_tab_mut() else {
            return false;
        };
        let count = tab.snapshot.hops.len();
        if count == 0 {
            return false;
        }
        let next = tab.selected_row.map_or(0, |row| (row + 1) % count);
        tab.selected_row = Some(next);
        tab.selected_hop = Some(next);
        tab.auto_select_last = false;
        tab.pending_selection = None;
        let row = table::table_row_for_hop(&layout, &tab.snapshot, next);
        let visible = table::table_visible_rows(&layout).max(1);
        if row < tab.table_offset {
            tab.table_offset = row;
        } else if row >= tab.table_offset + visible {
            tab.table_offset = row + 1 - visible;
        }
        let visible_hops = hop_visible_count(&layout, count).max(1);
        if next < tab.hop_offset {
            tab.hop_offset = next;
        } else if next >= tab.hop_offset + visible_hops {
            tab.hop_offset = next + 1 - visible_hops;
        }
        self.mark_state_dirty();
        self.needs_redraw = true;
        true
    }
}
