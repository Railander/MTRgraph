#!/bin/sh
# Single-command verification gate for MTRgraph.
#
# Modes:
#   scripts/verify.sh --fast   fmt, Linux clippy, unit tests, unsafe audit
#   scripts/verify.sh          default: + Windows clippy, full & all-features tests,
#                              zero-crate check, shellcheck
#   scripts/verify.sh --ci     default + release build, ELF DT_NEEDED check,
#                              release tests, package-list check, actionlint

set -eu

usage() {
    cat <<'EOF'
usage: scripts/verify.sh [--fast | --ci]

  --fast      quick inner-loop check (fmt, Linux clippy, lib tests, unsafe audit)
  --ci        full CI-parity check (adds release build/tests, ELF/package/workflow checks)
  -h, --help  show this help
EOF
}

mode=default
for arg in "$@"; do
    case "$arg" in
        --fast) mode=fast ;;
        --ci) mode=ci ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "verify: unknown option: $arg" >&2
            usage >&2
            exit 2
            ;;
    esac
done

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

CARGO=${CARGO:-cargo}

step() {
    printf '==> %s\n' "$1"
}

step "cargo fmt --check"
"$CARGO" fmt --check

step "cargo clippy (Linux, all targets, all features)"
"$CARGO" clippy --all-targets --all-features -- -D warnings

if [ "$mode" = "fast" ]; then
    step "cargo test --lib"
    "$CARGO" test --lib

    step "scripts/check-unsafe.sh"
    sh scripts/check-unsafe.sh

    echo "verify: ok (fast)"
    exit 0
fi

if command -v rustup >/dev/null 2>&1 \
    && rustup target list --installed | grep -qx 'x86_64-pc-windows-gnu'; then
    step "cargo clippy (Windows GNU, all targets, all features)"
    "$CARGO" clippy --target x86_64-pc-windows-gnu --all-targets --all-features -- -D warnings
else
    echo "verify: skipping Windows clippy (x86_64-pc-windows-gnu target not installed)" >&2
fi

step "cargo test (default features)"
"$CARGO" test

step "cargo test (--all-features)"
"$CARGO" test --all-features

step "scripts/check-unsafe.sh"
sh scripts/check-unsafe.sh

step "zero-crate and build.rs check"
if [ -e build.rs ]; then
    echo "verify: build.rs is forbidden" >&2
    exit 1
fi
tree=$("$CARGO" tree --locked --prefix none)
count=$(printf '%s\n' "$tree" | sed '/^$/d' | wc -l)
if [ "$count" -ne 1 ]; then
    printf '%s\n' "$tree" >&2
    echo "verify: expected exactly 1 entry in cargo tree, got $count" >&2
    exit 1
fi
case "$tree" in
    "mtrg "*) ;;
    *)
        printf '%s\n' "$tree" >&2
        echo "verify: cargo tree does not start with mtrg" >&2
        exit 1
        ;;
esac

step "shell syntax and shellcheck"
for s in scripts/build.sh scripts/check-unsafe.sh scripts/verify.sh; do
    sh -n "$s"
done
for s in packaging/*.sh; do
    bash -n "$s"
done
if command -v shellcheck >/dev/null 2>&1; then
    shellcheck scripts/build.sh scripts/check-unsafe.sh scripts/verify.sh packaging/*.sh
else
    echo "verify: shellcheck not found; syntax checks only" >&2
fi

if [ "$mode" = "ci" ]; then
    step "cargo build --release --locked"
    "$CARGO" build --release --locked

    step "Linux ELF DT_NEEDED check"
    if command -v objdump >/dev/null 2>&1; then
        needed=$(objdump -p target/release/mtrg | awk '/NEEDED/ {print $2}' | sort -u)
        if printf '%s\n' "$needed" | grep -qi 'libX11'; then
            echo "verify: Linux binary must dlopen libX11, not link it via DT_NEEDED" >&2
            exit 1
        fi
    else
        echo "verify: warning: objdump not found; skipping DT_NEEDED check" >&2
    fi

    step "cargo test --release --locked (--skip perf_)"
    "$CARGO" test --release --locked -- --skip perf_

    step "cargo package --list sanity"
    pkg_list=$("$CARGO" package --list --allow-dirty)
    if printf '%s\n' "$pkg_list" | grep -Eq '^(AGENTS|ARCHITECTURE|PURPOSE)\.md$|^docs/(SECURITY|TESTING)\.md$'; then
        echo "verify: internal docs leaked into cargo package --list" >&2
        exit 1
    fi

    if command -v actionlint >/dev/null 2>&1; then
        step "actionlint"
        actionlint .github/workflows/*.yml
    fi
fi

echo "verify: ok ($mode)"
