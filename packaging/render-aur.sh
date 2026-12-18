#!/usr/bin/env bash
# Render PKGBUILD and .SRCINFO for the AUR `mtrg` source package.
# Because MTRgraph has zero crate dependencies, Arch builds natively offline
# on any architecture (x86_64, aarch64) in seconds with no glibc sensitivity.

set -euo pipefail

usage() {
    cat <<'EOF'
usage: packaging/render-aur.sh --version <X.Y.Z> --tarball-sha256 <sha256> --out-dir <dir>
EOF
}

version=""
sha256=""
out_dir=""

require_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "render-aur: option requires an argument: $1" >&2
        usage >&2
        exit 2
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) require_arg "$@"; version=$2; shift 2 ;;
        --tarball-sha256) require_arg "$@"; sha256=$2; shift 2 ;;
        --out-dir) require_arg "$@"; out_dir=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "render-aur: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$version" ] || [ -z "$sha256" ] || [ -z "$out_dir" ]; then
    usage >&2
    exit 2
fi

mkdir -p "$out_dir"

cat > "$out_dir/PKGBUILD" <<EOF
# Maintainer: Railander <leandro_dominic@hotmail.com>
pkgname=mtrg
pkgver=${version}
pkgrel=1
pkgdesc='Dependency-free per-hop latency and packet-loss monitor with a live timeline'
arch=('x86_64' 'aarch64')
url='https://github.com/Railander/MTRgraph'
license=('GPL-2.0-only' 'OFL-1.1')
depends=('glibc' 'gcc-libs')
makedepends=('cargo')
optdepends=('libx11: GUI mode (not required for --headless)')
source=("\${pkgname}-\${pkgver}.tar.gz::\${url}/archive/refs/tags/v\${pkgver}.tar.gz")
sha256sums=('${sha256}')

build() {
    cd "MTRgraph-\${pkgver}"
    export RUSTUP_TOOLCHAIN=stable
    cargo build --release --locked --offline
}

check() {
    cd "MTRgraph-\${pkgver}"
    export RUSTUP_TOOLCHAIN=stable
    cargo test --release --locked --offline -- --skip perf_
}

package() {
    cd "MTRgraph-\${pkgver}"
    install -Dm755 target/release/mtrg "\${pkgdir}/usr/bin/mtrg"
    install -Dm644 assets/mtrg.desktop "\${pkgdir}/usr/share/applications/mtrg.desktop"
    install -Dm644 assets/icon.svg "\${pkgdir}/usr/share/icons/hicolor/scalable/apps/mtrg.svg"
    install -Dm644 assets/io.github.railander.MTRgraph.metainfo.xml \
        "\${pkgdir}/usr/share/metainfo/io.github.railander.MTRgraph.metainfo.xml"
    install -Dm644 docs/mtrg.1 "\${pkgdir}/usr/share/man/man1/mtrg.1"
    install -Dm644 LICENSE "\${pkgdir}/usr/share/licenses/\${pkgname}/LICENSE"
    install -Dm644 NOTICE "\${pkgdir}/usr/share/licenses/\${pkgname}/NOTICE"
    install -Dm644 assets/fonts/NOTICE.md "\${pkgdir}/usr/share/licenses/\${pkgname}/NOTICE-fonts.md"
    install -Dm644 assets/fonts/LICENSE-Monaspace.txt \
        "\${pkgdir}/usr/share/licenses/\${pkgname}/LICENSE-Monaspace.txt"
}
EOF

cat > "$out_dir/.SRCINFO" <<EOF
pkgbase = mtrg
	pkgdesc = Dependency-free per-hop latency and packet-loss monitor with a live timeline
	pkgver = ${version}
	pkgrel = 1
	url = https://github.com/Railander/MTRgraph
	arch = x86_64
	arch = aarch64
	license = GPL-2.0-only
	license = OFL-1.1
	makedepends = cargo
	depends = glibc
	depends = gcc-libs
	optdepends = libx11: GUI mode (not required for --headless)
	source = mtrg-${version}.tar.gz::https://github.com/Railander/MTRgraph/archive/refs/tags/v${version}.tar.gz
	sha256sums = ${sha256}

pkgname = mtrg
EOF

echo "rendered: $out_dir/PKGBUILD and $out_dir/.SRCINFO"
