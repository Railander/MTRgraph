//! Strict, manual command-line parser.
//!
//! Parsing is pure: it never touches the filesystem, prints nothing, and
//! returns a [`CliError`] for every invalid invocation. `main` maps that error
//! to exit code 2.

use std::error::Error;
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;

use crate::config::{self, IpVersion};
use crate::i18n::Lang;
use crate::ui::theme::ThemeChoice;

/// Crate version, also printed by `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Short major/minor release label shown in the Help overlay (`v1.0`).
pub const RELEASE_LABEL: &str = concat!(
    "v",
    env!("CARGO_PKG_VERSION_MAJOR"),
    ".",
    env!("CARGO_PKG_VERSION_MINOR")
);

const USAGE: &str = "\
MTRgraph - per-hop latency and packet-loss monitor

USAGE:
  mtrg [OPTIONS] <HOST>
  mtrg [OPTIONS]            GUI host launcher (no monitor started)

TARGET:
  <HOST>                    ASCII hostname, IPv4, or IPv6 address (max 253 bytes)
  Without a target the GUI opens an empty launcher or restores the saved
  live tabs; --headless still requires a target.

OPTIONS:
  --interval-ms <100..10000>     sampling interval (default 1000)
  --timeout-ms <50..10000>       probe timeout (default min(1000, interval))
  --max-hops <1..64>             hops to probe (default 30)
  --packet-size <16..1472>       ICMP payload size in bytes (default 16)
  --dscp <0..63>                 6-bit DSCP code point (default 0)
  --ip-version <auto|ipv4|ipv6>  IP protocol preference (default: saved, else auto)
  --retain-hours <1..168>        in-memory retention (default 168)
  --no-rdns                      disable reverse-DNS and ASN lookups
  --headless                     no GUI; status lines on stdout
  --stdio-ui                     stream software UI framebuffer/events on stdio
  --duration-secs <N>            clean exit after N seconds
  --demo                         deterministic synthetic 12-hop session
  --theme <dark|light>           UI theme (default: saved, else build)
  --lang <en|ptbr>               UI language (default: saved, else build)
  --ui-scale <1|2>               UI scale (default: saved, else 1)
  --screenshot <PATH>            write one new frame as PPM and exit
  --exit-after-ms <N>            GUI auto-exit deadline (default 1500 with --screenshot)
  --help                         print this help and exit 0
  --version                      print the version and exit 0

CONFLICTS:
  --screenshot with --headless or --stdio-ui; --stdio-ui with --headless.

EXIT CODES:
  0 clean completion, 1 runtime error, 2 usage or validation error.
";

/// Parsed options for a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// Target hostname or IP literal; `None` opens the GUI host launcher.
    pub target: Option<String>,
    /// Sampling interval in milliseconds.
    pub interval_ms: u64,
    /// Probe timeout in milliseconds, already defaulted from the interval.
    pub timeout_ms: u64,
    /// Maximum TTL to probe.
    pub max_hops: u8,
    /// ICMP echo payload size in bytes (`16..=1472`).
    pub packet_size: u16,
    /// 6-bit DSCP code point (`0..=63`).
    pub dscp: u8,
    /// Preferred IP protocol family.
    pub ip_version: IpVersion,
    /// Whether `--ip-version` was given explicitly, overriding saved settings.
    pub ip_version_explicit: bool,
    /// In-memory retention in hours.
    pub retain_hours: u32,
    /// Disable reverse-DNS.
    pub no_rdns: bool,
    /// Run without a window.
    pub headless: bool,
    /// Run the software UI over stdin/stdout (RLE framebuffer + ASCII events).
    pub stdio_ui: bool,
    /// Clean exit after this many seconds.
    pub duration_secs: Option<u64>,
    /// Use the synthetic demo engine.
    pub demo: bool,
    /// Dark or light UI theme.
    pub theme: ThemeChoice,
    /// UI language (build-dependent default; see [`Lang::DEFAULT`]).
    pub lang: Lang,
    /// Integer UI scale (1 or 2).
    pub ui_scale: u32,
    /// Whether `--theme` was given explicitly, overriding saved settings.
    pub theme_explicit: bool,
    /// Whether `--lang` was given explicitly, overriding saved settings.
    pub lang_explicit: bool,
    /// Whether `--ui-scale` was given explicitly, overriding saved settings.
    pub ui_scale_explicit: bool,
    /// Screenshot path for the deterministic PPM hook.
    pub screenshot: Option<PathBuf>,
    /// Screenshot/auto-exit deadline in milliseconds.
    pub exit_after_ms: u64,
    /// Whether `--exit-after-ms` was given explicitly (not just the default).
    pub exit_after_explicit: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            target: None,
            interval_ms: config::DEFAULT_INTERVAL_MS,
            timeout_ms: config::DEFAULT_TIMEOUT_MS,
            max_hops: config::DEFAULT_MAX_HOPS,
            packet_size: config::DEFAULT_PACKET_SIZE,
            dscp: config::DEFAULT_DSCP,
            ip_version: IpVersion::Auto,
            ip_version_explicit: false,
            retain_hours: config::DEFAULT_RETAIN_HOURS,
            no_rdns: false,
            headless: false,
            stdio_ui: false,
            duration_secs: None,
            demo: false,
            theme: ThemeChoice::default(),
            lang: Lang::default(),
            ui_scale: 1,
            theme_explicit: false,
            lang_explicit: false,
            ui_scale_explicit: false,
            screenshot: None,
            exit_after_ms: config::DEFAULT_SCREENSHOT_EXIT_MS,
            exit_after_explicit: false,
        }
    }
}

/// What the parser decided the process should do.
///
/// This value is constructed once at startup and immediately consumed; keeping
/// `Run(Args)` inline is simpler than boxing the whole option set for a size
/// lint that only fires on some pointer-width targets.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Print [`usage`] and exit 0.
    Help,
    /// Print the version and exit 0.
    Version,
    /// Run a monitor with validated arguments.
    Run(Args),
}

/// A strict command-line validation error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliError {
    /// A flag not present in the documented surface.
    UnknownOption(String),
    /// An option that needs a value did not get one.
    MissingValue(&'static str),
    /// A value was present but had the wrong shape.
    InvalidValue {
        /// Option name.
        option: &'static str,
        /// Expected shape, e.g. `dark or light`.
        expected: &'static str,
    },
    /// A numeric value was outside its documented bounds.
    OutOfRange {
        /// Option name.
        option: &'static str,
        /// Inclusive minimum.
        min: u64,
        /// Inclusive maximum.
        max: u64,
    },
    /// The target failed hostname validation.
    InvalidTarget(TargetError),
    /// No target, replay file, or demo mode was given.
    MissingTarget,
    /// More than one positional argument was given.
    MultipleTargets,
    /// Two documented flags cannot be combined.
    Conflict {
        /// First flag.
        a: &'static str,
        /// Second flag.
        b: &'static str,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOption(option) => {
                write!(f, "unknown option '{}'", sanitize_for_error(option))
            }
            Self::MissingValue(option) => write!(f, "option {option} requires a value"),
            Self::InvalidValue { option, expected } => {
                write!(f, "invalid value for {option}; expected {expected}")
            }
            Self::OutOfRange { option, min, max } => {
                write!(f, "value for {option} must be in {min}..={max}")
            }
            Self::InvalidTarget(reason) => write!(f, "invalid target: {reason}"),
            Self::MissingTarget => f.write_str("expected a target host or --demo"),
            Self::MultipleTargets => f.write_str("only one target may be given"),
            Self::Conflict { a, b } => write!(f, "{a} conflicts with {b}"),
        }
    }
}

impl CliError {
    /// Localized text for errors that can reach the graphical host field.
    ///
    /// CLI diagnostics stay in English; this is used when the GUI mirrors a
    /// validation failure into the interface.
    pub fn localized(&self, lang: Lang) -> String {
        match self {
            Self::InvalidTarget(reason) => match lang {
                Lang::En => format!("invalid target: {}", reason.message(lang)),
                Lang::PtBr => format!("alvo inválido: {}", reason.message(lang)),
            },
            other => other.to_string(),
        }
    }
}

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

impl Error for CliError {}

/// Return the full help text.
pub fn usage() -> &'static str {
    USAGE
}

/// Return the `--version` line without a trailing newline.
pub fn version_line() -> String {
    format!("mtrg {VERSION}")
}

/// Parse a command line, excluding the program name.
pub fn parse<I>(args: I) -> Result<Action, CliError>
where
    I: IntoIterator<Item = String>,
{
    let mut out = Args::default();
    let mut it = args.into_iter();

    let mut timeout_set = false;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--help" => return Ok(Action::Help),
            "--version" => return Ok(Action::Version),
            "--interval-ms" => {
                let value = take_value(&mut it, "--interval-ms")?;
                out.interval_ms = parse_bounded(
                    &value,
                    "--interval-ms",
                    config::MIN_INTERVAL_MS,
                    config::MAX_INTERVAL_MS,
                )?;
            }
            "--timeout-ms" => {
                let value = take_value(&mut it, "--timeout-ms")?;
                out.timeout_ms = parse_bounded(
                    &value,
                    "--timeout-ms",
                    config::MIN_TIMEOUT_MS,
                    config::MAX_TIMEOUT_MS,
                )?;
                timeout_set = true;
            }
            "--max-hops" => {
                let value = take_value(&mut it, "--max-hops")?;
                let hops = parse_bounded(
                    &value,
                    "--max-hops",
                    u64::from(config::MIN_MAX_HOPS),
                    u64::from(config::MAX_MAX_HOPS),
                )?;
                out.max_hops = hops as u8;
            }
            "--packet-size" => {
                let value = take_value(&mut it, "--packet-size")?;
                let size = parse_bounded(
                    &value,
                    "--packet-size",
                    u64::from(config::MIN_PACKET_SIZE),
                    u64::from(config::MAX_PACKET_SIZE),
                )?;
                out.packet_size = size as u16;
            }
            "--dscp" => {
                let value = take_value(&mut it, "--dscp")?;
                let dscp = parse_bounded(&value, "--dscp", 0, u64::from(config::MAX_DSCP))?;
                out.dscp = dscp as u8;
            }
            "--ip-version" => {
                let value = take_value(&mut it, "--ip-version")?;
                out.ip_version = IpVersion::parse(&value).ok_or(CliError::InvalidValue {
                    option: "--ip-version",
                    expected: "auto, ipv4, or ipv6",
                })?;
                out.ip_version_explicit = true;
            }
            "--retain-hours" => {
                let value = take_value(&mut it, "--retain-hours")?;
                let hours = parse_bounded(
                    &value,
                    "--retain-hours",
                    u64::from(config::MIN_RETAIN_HOURS),
                    u64::from(config::MAX_RETAIN_HOURS),
                )?;
                out.retain_hours = hours as u32;
            }
            "--no-rdns" => out.no_rdns = true,
            "--headless" => out.headless = true,
            "--stdio-ui" => out.stdio_ui = true,
            "--duration-secs" => {
                let value = take_value(&mut it, "--duration-secs")?;
                out.duration_secs = Some(parse_unbounded(&value, "--duration-secs")?);
            }
            "--demo" => out.demo = true,
            "--theme" => {
                let value = take_value(&mut it, "--theme")?;
                out.theme = ThemeChoice::parse(&value).ok_or(CliError::InvalidValue {
                    option: "--theme",
                    expected: "dark or light",
                })?;
                out.theme_explicit = true;
            }
            "--lang" => {
                let value = take_value(&mut it, "--lang")?;
                out.lang = Lang::parse(&value).ok_or(CliError::InvalidValue {
                    option: "--lang",
                    expected: "en or ptbr",
                })?;
                out.lang_explicit = true;
            }
            "--ui-scale" => {
                let value = take_value(&mut it, "--ui-scale")?;
                let scale = parse_bounded(&value, "--ui-scale", 1, 2)?;
                out.ui_scale = scale as u32;
                out.ui_scale_explicit = true;
            }
            "--screenshot" => {
                let value = take_value(&mut it, "--screenshot")?;
                out.screenshot = Some(PathBuf::from(value));
            }
            "--exit-after-ms" => {
                let value = take_value(&mut it, "--exit-after-ms")?;
                out.exit_after_ms = parse_unbounded(&value, "--exit-after-ms")?;
                out.exit_after_explicit = true;
            }
            _ if arg.starts_with('-') => return Err(CliError::UnknownOption(arg)),
            _ => {
                if out.target.is_some() {
                    return Err(CliError::MultipleTargets);
                }
                out.target = Some(arg);
            }
        }
    }

    if !timeout_set {
        out.timeout_ms = out.interval_ms.min(config::DEFAULT_TIMEOUT_MS);
    }

    if out.screenshot.is_some() && out.headless {
        return Err(conflict("--screenshot", "--headless"));
    }
    if out.stdio_ui && out.headless {
        return Err(conflict("--stdio-ui", "--headless"));
    }
    if out.stdio_ui && out.screenshot.is_some() {
        return Err(conflict("--stdio-ui", "--screenshot"));
    }

    if out.target.is_none() {
        if out.demo {
            out.target = Some("demo".to_string());
        } else if out.headless {
            // A window without a target is a valid empty launcher, but
            // headless mode still needs a target to monitor.
            return Err(CliError::MissingTarget);
        }
    }

    if let Some(target) = out.target.as_deref() {
        validate_target(target)?;
    }

    Ok(Action::Run(out))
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

fn take_value<I>(it: &mut I, option: &'static str) -> Result<String, CliError>
where
    I: Iterator<Item = String>,
{
    match it.next() {
        Some(value) if !value.is_empty() && !value.starts_with("--") => Ok(value),
        _ => Err(CliError::MissingValue(option)),
    }
}

fn parse_bounded(value: &str, option: &'static str, min: u64, max: u64) -> Result<u64, CliError> {
    let parsed = parse_unbounded(value, option)?;
    if (min..=max).contains(&parsed) {
        Ok(parsed)
    } else {
        Err(CliError::OutOfRange { option, min, max })
    }
}

fn parse_unbounded(value: &str, option: &'static str) -> Result<u64, CliError> {
    value.parse::<u64>().map_err(|_| CliError::InvalidValue {
        option,
        expected: "a non-negative integer",
    })
}

fn conflict(a: &'static str, b: &'static str) -> CliError {
    CliError::Conflict { a, b }
}

fn sanitize_for_error(value: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(items: &[&str]) -> Result<Action, CliError> {
        parse(items.iter().map(|item| (*item).to_string()))
    }

    fn args(items: &[&str]) -> Args {
        match parse_args(items) {
            Ok(Action::Run(args)) => args,
            Ok(other) => panic!("expected Run, got {other:?}"),
            Err(error) => panic!("expected Run, got error: {error}"),
        }
    }

    fn error(items: &[&str]) -> CliError {
        match parse_args(items) {
            Err(error) => error,
            Ok(other) => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn defaults_are_documented_values() {
        let parsed = args(&["example.com"]);
        assert_eq!(parsed.target.as_deref(), Some("example.com"));
        assert_eq!(parsed.interval_ms, 1000);
        assert_eq!(parsed.timeout_ms, 1000);
        assert_eq!(parsed.max_hops, 30);
        assert_eq!(parsed.retain_hours, config::DEFAULT_RETAIN_HOURS);
        assert!(!parsed.no_rdns);
        assert!(!parsed.headless);
        assert_eq!(parsed.duration_secs, None);
        assert!(!parsed.demo);
        assert_eq!(parsed.theme, ThemeChoice::default());
        assert_eq!(parsed.lang, Lang::default());
        assert_eq!(parsed.ui_scale, 1);
        assert!(!parsed.theme_explicit);
        assert!(!parsed.lang_explicit);
        assert!(!parsed.ui_scale_explicit);
        assert_eq!(parsed.screenshot, None);
        assert_eq!(parsed.exit_after_ms, 1500);
        assert!(!parsed.exit_after_explicit);
    }

    #[test]
    fn every_value_flag_is_accepted() {
        let parsed = args(&[
            "--interval-ms",
            "250",
            "--timeout-ms",
            "200",
            "--max-hops",
            "12",
            "--retain-hours",
            "6",
            "--no-rdns",
            "--headless",
            "--duration-secs",
            "30",
            "--theme",
            "light",
            "--lang",
            "ptbr",
            "--ui-scale",
            "2",
            "--exit-after-ms",
            "2500",
            "example.com",
        ]);
        assert_eq!(parsed.interval_ms, 250);
        assert_eq!(parsed.timeout_ms, 200);
        assert_eq!(parsed.max_hops, 12);
        assert_eq!(parsed.retain_hours, 6);
        assert!(parsed.no_rdns);
        assert!(parsed.headless);
        assert_eq!(parsed.duration_secs, Some(30));
        assert_eq!(parsed.theme, ThemeChoice::Light);
        assert_eq!(parsed.lang, Lang::PtBr);
        assert_eq!(parsed.ui_scale, 2);
        assert!(parsed.theme_explicit);
        assert!(parsed.lang_explicit);
        assert!(parsed.ui_scale_explicit);
        assert_eq!(parsed.exit_after_ms, 2500);
        assert!(parsed.exit_after_explicit);
        assert_eq!(parsed.target.as_deref(), Some("example.com"));
    }

    #[test]
    fn boolean_flags_work_without_values() {
        let parsed = args(&["--no-rdns", "--headless", "127.0.0.1"]);
        assert!(parsed.no_rdns);
        assert!(parsed.headless);
    }

    #[test]
    fn timeout_defaults_follow_the_interval() {
        assert_eq!(args(&["--interval-ms", "250", "a.example"]).timeout_ms, 250);
        assert_eq!(
            args(&["--interval-ms", "5000", "a.example"]).timeout_ms,
            1000
        );
        assert_eq!(
            args(&["--interval-ms", "5000", "--timeout-ms", "2000", "a.example"]).timeout_ms,
            2000
        );
    }

    #[test]
    fn numeric_bounds_are_enforced() {
        for value in ["99", "10001"] {
            assert!(matches!(
                error(&["--interval-ms", value, "example.com"]),
                CliError::OutOfRange { .. }
            ));
        }
        for value in ["49", "10001"] {
            assert!(matches!(
                error(&["--timeout-ms", value, "example.com"]),
                CliError::OutOfRange { .. }
            ));
        }
        for value in ["0", "65"] {
            assert!(matches!(
                error(&["--max-hops", value, "example.com"]),
                CliError::OutOfRange { .. }
            ));
        }
        let over_max_retain = (u64::from(config::MAX_RETAIN_HOURS) + 1).to_string();
        for value in ["0", over_max_retain.as_str()] {
            assert!(matches!(
                error(&["--retain-hours", value, "example.com"]),
                CliError::OutOfRange { .. }
            ));
        }
        for value in ["0", "3"] {
            assert!(matches!(
                error(&["--ui-scale", value, "example.com"]),
                CliError::OutOfRange { .. }
            ));
        }
        assert!(matches!(
            error(&["--interval-ms", "ten", "example.com"]),
            CliError::InvalidValue { .. }
        ));
        assert!(matches!(
            error(&["--max-hops", "-1", "example.com"]),
            CliError::InvalidValue { .. }
        ));
    }

    #[test]
    fn boundary_values_are_accepted() {
        let max_retain = config::MAX_RETAIN_HOURS.to_string();
        assert_eq!(
            args(&[
                "--interval-ms",
                "100",
                "--timeout-ms",
                "50",
                "--max-hops",
                "1",
                "--retain-hours",
                "1",
                "--ui-scale",
                "1",
                "a.example",
            ])
            .max_hops,
            1
        );
        assert_eq!(
            args(&[
                "--interval-ms",
                "10000",
                "--timeout-ms",
                "10000",
                "--max-hops",
                "64",
                "--retain-hours",
                &max_retain,
                "--ui-scale",
                "2",
                "a.example",
            ])
            .max_hops,
            64
        );
    }

    #[test]
    fn help_and_version_are_actions() {
        assert!(matches!(parse_args(&["--help"]), Ok(Action::Help)));
        assert!(matches!(parse_args(&["--version"]), Ok(Action::Version)));
        assert!(matches!(
            parse_args(&["--interval-ms", "500", "--help"]),
            Ok(Action::Help)
        ));
        assert!(matches!(
            parse_args(&["example.com", "--version"]),
            Ok(Action::Version)
        ));
        assert!(usage().contains("--interval-ms"));
        assert_eq!(version_line(), format!("mtrg {VERSION}"));
        assert_eq!(
            RELEASE_LABEL,
            format!(
                "v{}.{}",
                env!("CARGO_PKG_VERSION_MAJOR"),
                env!("CARGO_PKG_VERSION_MINOR")
            )
        );
    }

    #[test]
    fn demo_without_a_target_uses_a_demo_label() {
        let parsed = args(&["--demo"]);
        assert!(parsed.demo);
        assert_eq!(parsed.target.as_deref(), Some("demo"));
        let parsed = args(&["--demo", "example.com"]);
        assert_eq!(parsed.target.as_deref(), Some("example.com"));
    }

    #[test]
    fn screenshot_parses_and_keeps_the_default_deadline() {
        let parsed = args(&["--screenshot", "/tmp/frame.ppm", "--demo"]);
        assert_eq!(parsed.screenshot, Some(PathBuf::from("/tmp/frame.ppm")));
        assert_eq!(parsed.exit_after_ms, 1500);
        assert!(!parsed.exit_after_explicit);
        let parsed = args(&[
            "--screenshot",
            "/tmp/frame.ppm",
            "--exit-after-ms",
            "10",
            "--demo",
        ]);
        assert_eq!(parsed.exit_after_ms, 10);
        assert!(parsed.exit_after_explicit);
    }

    #[test]
    fn explicit_exit_deadline_is_tracked_without_a_screenshot() {
        let parsed = args(&["--exit-after-ms", "500", "--demo"]);
        assert_eq!(parsed.screenshot, None);
        assert_eq!(parsed.exit_after_ms, 500);
        assert!(parsed.exit_after_explicit);
        let parsed = args(&["--demo"]);
        assert_eq!(parsed.exit_after_ms, 1500);
        assert!(!parsed.exit_after_explicit);
    }

    #[test]
    fn documented_conflicts_are_rejected() {
        assert!(matches!(
            error(&["--screenshot", "a.ppm", "--headless", "example.com"]),
            CliError::Conflict { .. }
        ));
    }

    #[test]
    fn missing_and_unknown_options_are_rejected() {
        assert!(matches!(
            error(&["--interval-ms"]),
            CliError::MissingValue("--interval-ms")
        ));
        assert!(matches!(
            error(&["--interval-ms", "--no-rdns", "example.com"]),
            CliError::MissingValue("--interval-ms")
        ));
        assert!(matches!(
            error(&["--screenshot", "", "example.com"]),
            CliError::MissingValue("--screenshot")
        ));
        assert!(matches!(
            error(&["--bogus", "example.com"]),
            CliError::UnknownOption(_)
        ));
        assert!(matches!(error(&["-x"]), CliError::UnknownOption(_)));
        assert!(matches!(error(&["--"]), CliError::UnknownOption(_)));
    }

    #[test]
    fn error_text_sanitizes_control_characters() {
        let message = error(&["--bad\nflag"]).to_string();
        assert!(message.contains("unknown option"));
        assert!(!message.contains('\n'));
        assert!(message.contains('?'));
    }

    #[test]
    fn target_is_required_for_headless_mode() {
        // A GUI run without a target is the empty host launcher, not an error.
        let launcher = args(&[]);
        assert_eq!(launcher.target, None);
        assert!(!launcher.demo);
        assert!(!launcher.headless);

        assert_eq!(
            error(&["--headless", "--duration-secs", "5"]),
            CliError::MissingTarget
        );
    }

    #[test]
    fn screenshot_without_a_target_uses_the_empty_launcher() {
        let parsed = args(&["--screenshot", "/tmp/launcher.ppm"]);
        assert_eq!(parsed.target, None);
        assert_eq!(parsed.screenshot, Some(PathBuf::from("/tmp/launcher.ppm")));
        assert_eq!(parsed.exit_after_ms, 1500);
        assert!(!parsed.exit_after_explicit);

        let parsed = args(&["--screenshot", "/tmp/launcher.ppm", "--exit-after-ms", "10"]);
        assert_eq!(parsed.target, None);
        assert_eq!(parsed.exit_after_ms, 10);
        assert!(parsed.exit_after_explicit);
    }

    #[test]
    fn multiple_targets_are_rejected() {
        assert_eq!(
            error(&["example.com", "other.example"]),
            CliError::MultipleTargets
        );
    }

    #[test]
    fn theme_and_language_validation_is_strict() {
        assert!(matches!(
            error(&["--theme", "blue", "example.com"]),
            CliError::InvalidValue {
                option: "--theme",
                ..
            }
        ));
        assert_eq!(
            args(&["--theme", "dark", "example.com"]).theme,
            ThemeChoice::Dark
        );
        assert!(matches!(
            error(&["--lang", "fr", "example.com"]),
            CliError::InvalidValue {
                option: "--lang",
                ..
            }
        ));
        assert_eq!(args(&["--lang", "ptbr", "example.com"]).lang, Lang::PtBr);
        assert_eq!(args(&["--lang", "en", "example.com"]).lang, Lang::En);
    }

    #[test]
    fn invalid_targets_are_rejected() {
        let invalid = [
            "",
            "-example.com",
            "a b",
            "a\tb",
            "a/b",
            "a\\b",
            "example.com:443",
            "http://example.com",
            "user@example.com",
            "example.com?x",
            "example.com#x",
            "example.com%eth0",
            "caf\u{e9}.example",
            ".example.com",
            "a..example",
            "a-.example",
            "a.-b.example",
            "example.com..",
            ".",
        ];
        for target in invalid {
            assert!(
                validate_target(target).is_err(),
                "expected rejection for {target:?}"
            );
        }

        let long_label = "a".repeat(64);
        assert!(validate_target(&long_label).is_err());

        let too_long = "a".repeat(254);
        assert!(validate_target(&too_long).is_err());
    }

    #[test]
    fn valid_targets_are_accepted() {
        let valid = [
            "example.com",
            "example.com.",
            "localhost",
            "host_1.example",
            "a-b.example",
            "192.0.2.1",
            "255.255.255.255",
            "0.0.0.0",
            "::1",
            "2001:db8::1",
            "2606:4700:4700::1111",
        ];
        for target in valid {
            assert!(validate_target(target).is_ok(), "rejected {target:?}");
        }

        let label = "a".repeat(63);
        let last = "b".repeat(61);
        let max_length = format!("{label}.{label}.{label}.{last}");
        assert_eq!(max_length.len(), 253);
        assert!(validate_target(&max_length).is_ok());
    }

    #[test]
    fn packet_size_dscp_and_ip_version_flags_are_validated() {
        let parsed = args(&[
            "--packet-size",
            "1472",
            "--dscp",
            "46",
            "--ip-version",
            "ipv6",
            "2001:db8::1",
        ]);
        assert_eq!(parsed.packet_size, 1472);
        assert_eq!(parsed.dscp, 46);
        assert_eq!(parsed.ip_version, crate::config::IpVersion::V6);
        assert!(parsed.ip_version_explicit);

        assert!(matches!(
            error(&["--packet-size", "15", "example.com"]),
            CliError::OutOfRange { .. }
        ));
        assert!(matches!(
            error(&["--packet-size", "1473", "example.com"]),
            CliError::OutOfRange { .. }
        ));
        assert!(matches!(
            error(&["--dscp", "64", "example.com"]),
            CliError::OutOfRange { .. }
        ));
        assert!(matches!(
            error(&["--ip-version", "ipv5", "example.com"]),
            CliError::InvalidValue { .. }
        ));
    }
}
