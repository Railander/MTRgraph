#!/bin/sh
# Build native and portable Windows release executables for MTRgraph.
#
# Output:
#   target/release/mtrg                           native binary
#   target/x86_64-pc-windows-gnu/release/mtrg.exe Windows portable executable
#
# Usage:
#   scripts/build.sh                 build native + Windows executable
#   scripts/build.sh --windows-only  skip the native build
#
# The Windows build needs the x86_64-pc-windows-gnu target and MinGW-w64.
# The executable uses the static GNU runtime and imports only Windows system
# DLLs, so it is a single portable file with no installer or runtime.

set -eu

usage() {
    cat <<'EOF'
usage: scripts/build.sh [--windows-only]

  --windows-only  skip the native Linux build
  -h, --help      show this help
EOF
}

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

windows_only=0
for arg in "$@"; do
    case "$arg" in
        --windows-only) windows_only=1 ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "build: unknown option: $arg" >&2
            usage >&2
            exit 2
            ;;
    esac
done

CARGO=${CARGO:-cargo}
if ! command -v "$CARGO" >/dev/null 2>&1; then
    echo "build: cargo not found; install Rust and put it on PATH" >&2
    exit 1
fi

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "$CARGO_TARGET_DIR" in
        /*) target_dir=$CARGO_TARGET_DIR ;;
        *) target_dir=$root/$CARGO_TARGET_DIR ;;
    esac
else
    target_dir=$root/target
fi

check_linux_elf() {
    bin=$1
    if command -v objdump >/dev/null 2>&1; then
        needed=$(objdump -p "$bin" | awk '/NEEDED/ {print $2}' | sort -u)
        if printf '%s\n' "$needed" | grep -qi 'libX11'; then
            echo "build: Linux binary must dlopen libX11, not link it via DT_NEEDED" >&2
            exit 1
        fi
    else
        echo "build: warning: objdump not found; Linux DT_NEEDED not checked" >&2
    fi
}

if [ "$windows_only" -eq 0 ]; then
    echo "build: native release"
    "$CARGO" build --release --locked --target-dir "$target_dir"
    native_bin=$target_dir/release/mtrg
    if [ ! -f "$native_bin" ]; then
        echo "build: expected native binary not found: $native_bin" >&2
        exit 1
    fi
    check_linux_elf "$native_bin"
fi

win_target=x86_64-pc-windows-gnu
win_rustflags=${RUSTFLAGS:-}

windows_failure() {
    cat >&2 <<'EOF'
build: Windows cross-build failed.
Install the target and MinGW-w64, then retry:
  rustup target add x86_64-pc-windows-gnu
  sudo apt install mingw-w64
EOF
    exit 1
}

check_windows_exe() {
    exe=$1
    if command -v file >/dev/null 2>&1; then
        description=$(file -b "$exe")
        case "$description" in
            *PE32+*) ;;
            *)
                echo "build: not a PE32+ executable: $description" >&2
                exit 1
                ;;
        esac
    fi
    if command -v x86_64-w64-mingw32-objdump >/dev/null 2>&1; then
        subsystem=$(x86_64-w64-mingw32-objdump -p "$exe" \
            | awk '/^Subsystem/ {print $2, $3, $4; exit}')
        case "$subsystem" in
            *"Windows GUI"*) ;;
            *)
                echo "build: expected the Windows GUI subsystem (no console window), got: $subsystem" >&2
                exit 1
                ;;
        esac
        imports=$(x86_64-w64-mingw32-objdump -p "$exe" \
            | awk '/DLL Name/ {print $3}' \
            | tr '[:upper:]' '[:lower:]' \
            | sort -u)
        printf '%s\n' "$imports"
        if printf '%s\n' "$imports" | grep -Eq '^lib(gcc|stdc\+\+|winpthread)'; then
            echo "build: MinGW runtime DLL found in the import table" >&2
            exit 1
        fi
        allowed='^(bcryptprimitives|bcrypt|gdi32|iphlpapi|kernel32|msvcrt|ntdll|api-ms-win-core-synch-l1-2-0|user32|ws2_32)\.dll$'
        if printf '%s\n' "$imports" | grep -Evq "$allowed"; then
            echo "build: non-system DLL found in the import table" >&2
            exit 1
        fi
    else
        echo "build: warning: x86_64-w64-mingw32-objdump not found; import table not checked" >&2
    fi
}

echo "build: Windows release"
if [ -f "$root/assets/mtrg.rc" ] && command -v x86_64-w64-mingw32-windres >/dev/null 2>&1; then
    mkdir -p "$target_dir/$win_target"
    res_obj="$target_dir/$win_target/mtrg-icon.o"
    x86_64-w64-mingw32-windres -I "$root/assets" "$root/assets/mtrg.rc" -O coff -o "$res_obj"
    win_rustflags="${win_rustflags:+$win_rustflags }-C link-arg=$res_obj"
fi
if ! RUSTFLAGS="$win_rustflags" "$CARGO" build --release --locked --target "$win_target" \
    --target-dir "$target_dir"; then
    windows_failure
fi
win_exe=$target_dir/$win_target/release/mtrg.exe
if [ ! -f "$win_exe" ]; then
    echo "build: expected executable not found: $win_exe" >&2
    exit 1
fi
check_windows_exe "$win_exe"

digest() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        echo unavailable
    fi
}

if [ "$windows_only" -eq 0 ]; then
    printf 'built: %s (%s bytes)\n' "$native_bin" "$(wc -c < "$native_bin" | tr -d ' ')"
    printf 'sha256: %s\n' "$(digest "$native_bin")"
fi
printf 'built: %s (%s bytes)\n' "$win_exe" "$(wc -c < "$win_exe" | tr -d ' ')"
printf 'sha256: %s\n' "$(digest "$win_exe")"
printf 'portable: static GNU runtime, Windows system DLLs only\n'
