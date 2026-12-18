//! Strict, manual command-line parser.
//!
//! Parsing is pure: it never touches the filesystem, prints nothing, and
//! returns a [`CliError`] for every invalid invocation. `main` maps that error
//! to exit code 2.

mod target;
#[cfg(test)]
mod tests;

use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::config::{self, IpVersion};
use crate::i18n::Lang;
use crate::ui::theme::ThemeChoice;

pub use target::{TargetError, validate_target};

/// Crate version, also printed by `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Short major/minor release label shown in the Help overlay (`v1.2`).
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
  -h, --help                     print this help and exit 0
  -V, --version                  print the version and exit 0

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
    /// No target or demo mode was given when required (e.g. `--headless`).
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
                write!(f, "unknown option '{}'", target::sanitize_for_error(option))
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

impl Error for CliError {}

/// Return the full help text.
pub fn usage() -> &'static str {
    USAGE
}

/// Return the `--version` line without a trailing newline.
pub fn version_line() -> String {
    format!("mtrg {VERSION}")
}

/// Parse a UTF-8 command line, excluding the program name.
pub fn parse<I>(args: I) -> Result<Action, CliError>
where
    I: IntoIterator<Item = String>,
{
    parse_os(args.into_iter().map(OsString::from))
}

/// Parse raw OS command-line arguments, preserving non-UTF-8 `--screenshot`
/// paths on Unix.
pub fn parse_os<I>(args: I) -> Result<Action, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut out = Args::default();
    let mut it = args.into_iter();
    let mut timeout_set = false;

    while let Some(raw_arg) = it.next() {
        let arg = raw_arg.to_string_lossy();
        match arg.as_ref() {
            "--help" | "-h" => return Ok(Action::Help),
            "--version" | "-V" => return Ok(Action::Version),
            "--interval-ms" => {
                let value = take_utf8_value(&mut it, "--interval-ms")?;
                out.interval_ms = parse_bounded(
                    &value,
                    "--interval-ms",
                    config::MIN_INTERVAL_MS,
                    config::MAX_INTERVAL_MS,
                )?;
            }
            "--timeout-ms" => {
                let value = take_utf8_value(&mut it, "--timeout-ms")?;
                out.timeout_ms = parse_bounded(
                    &value,
                    "--timeout-ms",
                    config::MIN_TIMEOUT_MS,
                    config::MAX_TIMEOUT_MS,
                )?;
                timeout_set = true;
            }
            "--max-hops" => {
                let value = take_utf8_value(&mut it, "--max-hops")?;
                let hops = parse_bounded(
                    &value,
                    "--max-hops",
                    u64::from(config::MIN_MAX_HOPS),
                    u64::from(config::MAX_MAX_HOPS),
                )?;
                out.max_hops = hops as u8;
            }
            "--packet-size" => {
                let value = take_utf8_value(&mut it, "--packet-size")?;
                let size = parse_bounded(
                    &value,
                    "--packet-size",
                    u64::from(config::MIN_PACKET_SIZE),
                    u64::from(config::MAX_PACKET_SIZE),
                )?;
                out.packet_size = size as u16;
            }
            "--dscp" => {
                let value = take_utf8_value(&mut it, "--dscp")?;
                let dscp = parse_bounded(&value, "--dscp", 0, u64::from(config::MAX_DSCP))?;
                out.dscp = dscp as u8;
            }
            "--ip-version" => {
                let value = take_utf8_value(&mut it, "--ip-version")?;
                out.ip_version = IpVersion::parse(&value).ok_or(CliError::InvalidValue {
                    option: "--ip-version",
                    expected: "auto, ipv4, or ipv6",
                })?;
                out.ip_version_explicit = true;
            }
            "--retain-hours" => {
                let value = take_utf8_value(&mut it, "--retain-hours")?;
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
                let value = take_utf8_value(&mut it, "--duration-secs")?;
                out.duration_secs = Some(parse_unbounded(&value, "--duration-secs")?);
            }
            "--demo" => out.demo = true,
            "--theme" => {
                let value = take_utf8_value(&mut it, "--theme")?;
                out.theme = ThemeChoice::parse(&value).ok_or(CliError::InvalidValue {
                    option: "--theme",
                    expected: "dark or light",
                })?;
                out.theme_explicit = true;
            }
            "--lang" => {
                let value = take_utf8_value(&mut it, "--lang")?;
                out.lang = Lang::parse(&value).ok_or(CliError::InvalidValue {
                    option: "--lang",
                    expected: "en or ptbr",
                })?;
                out.lang_explicit = true;
            }
            "--ui-scale" => {
                let value = take_utf8_value(&mut it, "--ui-scale")?;
                let scale = parse_bounded(&value, "--ui-scale", 1, 2)?;
                out.ui_scale = scale as u32;
                out.ui_scale_explicit = true;
            }
            "--screenshot" => {
                let value = take_path_value(&mut it, "--screenshot")?;
                out.screenshot = Some(value);
            }
            "--exit-after-ms" => {
                let value = take_utf8_value(&mut it, "--exit-after-ms")?;
                out.exit_after_ms = parse_unbounded(&value, "--exit-after-ms")?;
                out.exit_after_explicit = true;
            }
            _ if arg.starts_with('-') => return Err(CliError::UnknownOption(arg.into_owned())),
            _ => {
                if out.target.is_some() {
                    return Err(CliError::MultipleTargets);
                }
                let Ok(utf8) = raw_arg.into_string() else {
                    return Err(CliError::InvalidTarget(TargetError::NotAscii));
                };
                out.target = Some(utf8);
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
            return Err(CliError::MissingTarget);
        }
    }

    if let Some(target) = out.target.as_deref() {
        validate_target(target)?;
    }

    Ok(Action::Run(out))
}

fn take_path_value<I>(it: &mut I, option: &'static str) -> Result<PathBuf, CliError>
where
    I: Iterator<Item = OsString>,
{
    match it.next() {
        Some(value) if !value.is_empty() && !value.to_string_lossy().starts_with("--") => {
            Ok(PathBuf::from(value))
        }
        _ => Err(CliError::MissingValue(option)),
    }
}

fn take_utf8_value<I>(it: &mut I, option: &'static str) -> Result<String, CliError>
where
    I: Iterator<Item = OsString>,
{
    match it.next() {
        Some(raw) if !raw.is_empty() => {
            let lossy = raw.to_string_lossy();
            if lossy.starts_with("--") {
                return Err(CliError::MissingValue(option));
            }
            Ok(lossy.into_owned())
        }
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

const fn conflict(a: &'static str, b: &'static str) -> CliError {
    CliError::Conflict { a, b }
}
