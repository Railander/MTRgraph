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
    assert_eq!(parsed.packet_size, config::DEFAULT_PACKET_SIZE);
    assert_eq!(parsed.dscp, config::DEFAULT_DSCP);
    assert_eq!(parsed.ip_version, IpVersion::Auto);
    assert!(!parsed.ip_version_explicit);
    assert_eq!(parsed.retain_hours, config::DEFAULT_RETAIN_HOURS);
    assert!(!parsed.no_rdns);
    assert!(!parsed.headless);
    assert!(!parsed.stdio_ui);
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
        "--packet-size",
        "256",
        "--dscp",
        "46",
        "--ip-version",
        "ipv6",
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
    assert_eq!(parsed.packet_size, 256);
    assert_eq!(parsed.dscp, 46);
    assert_eq!(parsed.ip_version, IpVersion::V6);
    assert!(parsed.ip_version_explicit);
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

    let stdio = args(&["--stdio-ui", "--demo"]);
    assert!(stdio.stdio_ui);
    assert!(stdio.demo);
    assert_eq!(stdio.target.as_deref(), Some("demo"));

    let stdio_launcher = args(&["--stdio-ui"]);
    assert!(stdio_launcher.stdio_ui);
    assert_eq!(stdio_launcher.target, None);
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
    assert!(matches!(parse_args(&["-h"]), Ok(Action::Help)));
    assert!(matches!(parse_args(&["--version"]), Ok(Action::Version)));
    assert!(matches!(parse_args(&["-V"]), Ok(Action::Version)));
    assert!(matches!(
        parse_args(&["--interval-ms", "500", "--help"]),
        Ok(Action::Help)
    ));
    assert!(matches!(
        parse_args(&["example.com", "--version"]),
        Ok(Action::Version)
    ));
    assert!(usage().contains("--interval-ms"));
    assert!(usage().contains("--stdio-ui"));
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
    assert!(matches!(
        error(&["--stdio-ui", "--headless", "example.com"]),
        CliError::Conflict { .. }
    ));
    assert!(matches!(
        error(&["--stdio-ui", "--screenshot", "a.ppm", "--demo"]),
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
