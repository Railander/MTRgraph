#!/usr/bin/env bash
# Assemble Linux release artifacts (.tar.gz, .deb, .rpm) from a compiled `mtrg` binary.
# Also enforces the glibc ceiling and verifies that libX11 is NOT hard-linked (DT_NEEDED).

set -euo pipefail

usage() {
    cat <<'EOF'
usage: packaging/build-linux-packages.sh \
    --binary <path> --version <X.Y.Z> --out-dir <dir> \
    [--max-glibc <2.36>] [--skip-rpm]
EOF
}

binary=""
version=""
out_dir=""
max_glibc="2.36"
skip_rpm=0

require_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "build-linux-packages: option requires an argument: $1" >&2
        usage >&2
        exit 2
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --binary) require_arg "$@"; binary=$2; shift 2 ;;
        --version) require_arg "$@"; version=$2; shift 2 ;;
        --out-dir) require_arg "$@"; out_dir=$2; shift 2 ;;
        --max-glibc) require_arg "$@"; max_glibc=$2; shift 2 ;;
        --skip-rpm) skip_rpm=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "build-linux-packages: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$binary" ] || [ -z "$version" ] || [ -z "$out_dir" ]; then
    usage >&2
    exit 2
fi

if [ ! -x "$binary" ]; then
    echo "build-linux-packages: binary not executable: $binary" >&2
    exit 1
fi

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
mkdir -p "$out_dir"
out_dir=$(CDPATH='' cd -- "$out_dir" && pwd)

# --- Binary sanity checks (Edge Case #1: glibc ceiling + X11 dlopen-only) ---
if command -v objdump >/dev/null 2>&1; then
    needed=$(objdump -p "$binary" | awk '/NEEDED/ {print $2}' | sort -u)
    printf 'ELF DT_NEEDED:\n%s\n' "$needed"
    if printf '%s\n' "$needed" | grep -qi 'libX11'; then
        echo "build-linux-packages: libX11 must be dlopen'd, not DT_NEEDED" >&2
        exit 1
    fi

    highest_glibc=$(objdump -T "$binary" \
        | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' \
        | sed 's/^GLIBC_//' \
        | sort -Vu \
        | tail -n 1 || true)
    if [ -n "$highest_glibc" ]; then
        echo "Highest GLIBC symbol version: $highest_glibc (ceiling: $max_glibc)"
        newest=$(printf '%s\n%s\n' "$max_glibc" "$highest_glibc" | sort -V | tail -n 1)
        if [ "$newest" != "$max_glibc" ]; then
            echo "::error::Linux binary requires GLIBC_${highest_glibc}, exceeding ceiling GLIBC_${max_glibc}. Build inside a Debian Bookworm (or older glibc) container." >&2
            exit 1
        fi
    fi
else
    echo "build-linux-packages: warning: objdump not found; skipping ELF DT_NEEDED and glibc checks" >&2
fi

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT

# --- 1. Portable Linux tarball (.tar.gz) ---
tar_root="$workdir/MTRgraph-linux-x86_64"
mkdir -p "$tar_root/fonts"
install -m 0755 "$binary" "$tar_root/mtrg"
install -m 0644 "$root/LICENSE" "$tar_root/LICENSE"
install -m 0644 "$root/NOTICE" "$tar_root/NOTICE"
install -m 0644 "$root/README.md" "$tar_root/README.md"
install -m 0644 "$root/docs/mtrg.1" "$tar_root/mtrg.1"
install -m 0644 "$root/assets/mtrg.desktop" "$tar_root/mtrg.desktop"
install -m 0644 "$root/assets/icon.svg" "$tar_root/mtrg.svg"
install -m 0644 "$root/assets/io.github.railander.MTRgraph.metainfo.xml" \
    "$tar_root/io.github.railander.MTRgraph.metainfo.xml"
install -m 0644 "$root/assets/fonts/NOTICE.md" "$tar_root/fonts/NOTICE.md"
install -m 0644 "$root/assets/fonts/LICENSE-Monaspace.txt" \
    "$tar_root/fonts/LICENSE-Monaspace.txt"

tar_out="$out_dir/MTRgraph-linux-x86_64.tar.gz"
tar -C "$workdir" -czf "$tar_out" MTRgraph-linux-x86_64
echo "built: $tar_out"

# --- 2. Debian / Ubuntu package (.deb) ---
if command -v dpkg-deb >/dev/null 2>&1; then
    deb_root="$workdir/deb"
    mkdir -p \
        "$deb_root/DEBIAN" \
        "$deb_root/usr/bin" \
        "$deb_root/usr/share/applications" \
        "$deb_root/usr/share/icons/hicolor/scalable/apps" \
        "$deb_root/usr/share/metainfo" \
        "$deb_root/usr/share/man/man1" \
        "$deb_root/usr/share/doc/mtrg"

    install -m 0755 "$binary" "$deb_root/usr/bin/mtrg"
    install -m 0644 "$root/assets/mtrg.desktop" \
        "$deb_root/usr/share/applications/mtrg.desktop"
    install -m 0644 "$root/assets/icon.svg" \
        "$deb_root/usr/share/icons/hicolor/scalable/apps/mtrg.svg"
    install -m 0644 "$root/assets/io.github.railander.MTRgraph.metainfo.xml" \
        "$deb_root/usr/share/metainfo/io.github.railander.MTRgraph.metainfo.xml"
    gzip -9n -c "$root/docs/mtrg.1" > "$deb_root/usr/share/man/man1/mtrg.1.gz"
    chmod 0644 "$deb_root/usr/share/man/man1/mtrg.1.gz"
    install -m 0644 "$root/NOTICE" "$deb_root/usr/share/doc/mtrg/NOTICE"
    install -m 0644 "$root/assets/fonts/NOTICE.md" \
        "$deb_root/usr/share/doc/mtrg/NOTICE-fonts.md"

    {
        cat <<'EOF'
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: MTRgraph
Upstream-Contact: Railander <leandro_dominic@hotmail.com>
Source: https://github.com/Railander/MTRgraph

Files: *
Copyright: Railander
License: GPL-2.0-only
 On Debian systems, the complete text of the GNU General Public License
 version 2 can be found in `/usr/share/common-licenses/GPL-2'.

Files: src/ui/font_outlines.rs
Copyright: 2023 GitHub (Monaspace Neon derivative: MTRgraph Mono)
License: OFL-1.1
EOF
        sed 's/^$/./; s/^/ /' "$root/assets/fonts/LICENSE-Monaspace.txt"
    } > "$deb_root/usr/share/doc/mtrg/copyright"
    chmod 0644 "$deb_root/usr/share/doc/mtrg/copyright"

    installed_kb=$(du -sk "$deb_root/usr" | awk '{print $1}')
    deb_glibc=${highest_glibc:-2.35}
    cat > "$deb_root/DEBIAN/control" <<EOF
Package: mtrg
Version: ${version}-1
Section: net
Priority: optional
Architecture: amd64
Installed-Size: ${installed_kb}
Maintainer: Railander <leandro_dominic@hotmail.com>
Homepage: https://github.com/Railander/MTRgraph
Depends: libc6 (>= ${deb_glibc})
Recommends: libx11-6
Description: Per-hop latency and packet-loss monitor with a live timeline
 MTRgraph continuously probes every hop to up to eight hosts and draws
 latency, packet loss, and route changes over time in a single native
 executable with zero third-party crate dependencies.
 .
 Uses unprivileged ICMP/ICMPv6 ping sockets (no root, setuid, or raw sockets)
 and retains history strictly in RAM. GUI mode loads libX11.so.6 dynamically;
 --headless requires no X11 libraries.
EOF

    deb_out="$out_dir/mtrg_${version}-1_amd64.deb"
    dpkg-deb --root-owner-group --build "$deb_root" "$deb_out" >/dev/null
    echo "built: $deb_out"
else
    echo "build-linux-packages: dpkg-deb not found; skipping .deb" >&2
fi

# --- 3. Fedora / RHEL / openSUSE package (.rpm) ---
if [ "$skip_rpm" -eq 0 ] && command -v rpmbuild >/dev/null 2>&1; then
    rpm_top="$workdir/rpmbuild"
    mkdir -p "$rpm_top"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}
    cp "$tar_out" "$rpm_top/SOURCES/MTRgraph-linux-x86_64.tar.gz"

    cat > "$rpm_top/SPECS/mtrg.spec" <<EOF
%global debug_package %{nil}

Name:           mtrg
Version:        ${version}
Release:        1
Summary:        Per-hop latency and packet-loss monitor with a live timeline
License:        GPL-2.0-only AND OFL-1.1
URL:            https://github.com/Railander/MTRgraph
Source0:        MTRgraph-linux-x86_64.tar.gz
ExclusiveArch:  x86_64
Recommends:     libX11.so.6()(64bit)

%description
MTRgraph continuously probes every hop to up to eight hosts and draws
latency, packet loss, and route changes over time in a single native
executable with zero third-party crate dependencies. Uses unprivileged
ICMP/ICMPv6 ping sockets and retains history strictly in RAM.

%prep
%setup -q -n MTRgraph-linux-x86_64

%install
install -Dm0755 mtrg %{buildroot}%{_bindir}/mtrg
install -Dm0644 mtrg.desktop %{buildroot}%{_datadir}/applications/mtrg.desktop
install -Dm0644 mtrg.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/mtrg.svg
install -Dm0644 io.github.railander.MTRgraph.metainfo.xml %{buildroot}%{_datadir}/metainfo/io.github.railander.MTRgraph.metainfo.xml
install -Dm0644 mtrg.1 %{buildroot}%{_mandir}/man1/mtrg.1

%files
%license LICENSE NOTICE fonts/NOTICE.md fonts/LICENSE-Monaspace.txt
%{_bindir}/mtrg
%{_datadir}/applications/mtrg.desktop
%{_datadir}/icons/hicolor/scalable/apps/mtrg.svg
%{_datadir}/metainfo/io.github.railander.MTRgraph.metainfo.xml
%{_mandir}/man1/mtrg.1*
EOF

    rpmbuild --define "_topdir $rpm_top" -bb "$rpm_top/SPECS/mtrg.spec" >/dev/null
    rpm_built=$(find "$rpm_top/RPMS/x86_64" -maxdepth 1 -name 'mtrg-*.rpm' | head -n 1)
    if [ -z "$rpm_built" ]; then
        echo "build-linux-packages: rpmbuild produced no rpm" >&2
        exit 1
    fi
    rpm_out="$out_dir/mtrg-${version}-1.x86_64.rpm"
    cp "$rpm_built" "$rpm_out"
    echo "built: $rpm_out"
elif [ "$skip_rpm" -eq 0 ]; then
    echo "build-linux-packages: rpmbuild not found; skipping .rpm" >&2
fi
