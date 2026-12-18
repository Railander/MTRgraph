//! Target hostname and IP address validation shared by the CLI, GUI host
//! entry field, and `ui-state.conf` persistence.

use std::fmt;
use std::net::IpAddr;

use crate::config;
use crate::i18n::Lang;

use super::CliError;

/// Why a target string failed validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetError {
    /// Empty input.
    Empty,
    /// More than 253 bytes.
    TooLong,
    /// Non-ASCII character.
    NotAscii,
    /// Leading `-` would look like an option.
    LeadingDash,
    /// The name is only a trailing root dot.
    EmptyHostname,
    /// A character outside the hostname alphabet.
    InvalidCharacter,
    /// Two dots in a row or a leading dot.
    EmptyLabel,
    /// A label longer than 63 bytes.
    LabelTooLong,
    /// A label that starts or ends with `-`.
    LabelDash,
}

impl TargetError {
    /// English or Brazilian Portuguese explanation.
    pub const fn message(self, lang: Lang) -> &'static str {
        match self {
            Self::Empty => crate::i18n::TARGET_EMPTY.get(lang),
            Self::TooLong => crate::i18n::TARGET_TOO_LONG.get(lang),
            Self::NotAscii => crate::i18n::TARGET_NOT_ASCII.get(lang),
            Self::LeadingDash => crate::i18n::TARGET_LEADING_DASH.get(lang),
            Self::EmptyHostname => crate::i18n::TARGET_EMPTY_HOSTNAME.get(lang),
            Self::InvalidCharacter => crate::i18n::TARGET_CHARSET.get(lang),
            Self::EmptyLabel => crate::i18n::TARGET_EMPTY_LABEL.get(lang),
            Self::LabelTooLong => crate::i18n::TARGET_LABEL_TOO_LONG.get(lang),
            Self::LabelDash => crate::i18n::TARGET_LABEL_DASH.get(lang),
        }
    }
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message(Lang::En))
    }
}

/// Validate a target hostname, IPv4 literal, or IPv6 literal.
///
/// Nothing is trimmed. Non-ASCII, control characters, whitespace, URL and path
/// punctuation are rejected. A DNS name may end with a single root dot.
pub fn validate_target(target: &str) -> Result<(), CliError> {
    if target.is_empty() {
        return Err(CliError::InvalidTarget(TargetError::Empty));
    }
    if target.len() > config::MAX_TARGET_LEN {
        return Err(CliError::InvalidTarget(TargetError::TooLong));
    }
    if !target.is_ascii() {
        return Err(CliError::InvalidTarget(TargetError::NotAscii));
    }
    if target.starts_with('-') {
        return Err(CliError::InvalidTarget(TargetError::LeadingDash));
    }
    if target.parse::<IpAddr>().is_ok() {
        return Ok(());
    }

    let host = target.strip_suffix('.').unwrap_or(target);
    if host.is_empty() {
        return Err(CliError::InvalidTarget(TargetError::EmptyHostname));
    }

    for byte in host.bytes() {
        if !matches!(
            byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'
        ) {
            return Err(CliError::InvalidTarget(TargetError::InvalidCharacter));
        }
    }

    for label in host.split('.') {
        if label.is_empty() {
            return Err(CliError::InvalidTarget(TargetError::EmptyLabel));
        }
        if label.len() > 63 {
            return Err(CliError::InvalidTarget(TargetError::LabelTooLong));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(CliError::InvalidTarget(TargetError::LabelDash));
        }
    }

    Ok(())
}

pub(super) fn sanitize_for_error(value: &str) -> String {
    value
        .chars()
        .take(40)
        .map(|ch| {
            if ch.is_ascii_graphic() && ch != '\'' && ch != '\\' {
                ch
            } else {
                '?'
            }
        })
        .collect()
}
