#!/usr/bin/env bash
# Render Formula/mtrg.rb for Railander/homebrew-tap.
# Uses the prebuilt Linux x86_64 tarball on Intel Linux (instant install, no rustc),
# and builds natively from the tag source tarball on Linux ARM64.

set -euo pipefail

usage() {
    cat <<'EOF'
usage: packaging/render-homebrew.sh \
    --version <X.Y.Z> \
    --linux-tarball-sha256 <sha256> \
    --source-tarball-sha256 <sha256> \
    --out-file <path>
EOF
}

version=""
linux_sha=""
source_sha=""
out_file=""

require_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "render-homebrew: option requires an argument: $1" >&2
        usage >&2
        exit 2
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) require_arg "$@"; version=$2; shift 2 ;;
        --linux-tarball-sha256) require_arg "$@"; linux_sha=$2; shift 2 ;;
        --source-tarball-sha256) require_arg "$@"; source_sha=$2; shift 2 ;;
        --out-file) require_arg "$@"; out_file=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "render-homebrew: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$version" ] || [ -z "$linux_sha" ] || [ -z "$source_sha" ] || [ -z "$out_file" ]; then
    usage >&2
    exit 2
fi

mkdir -p "$(dirname "$out_file")"

cat > "$out_file" <<EOF
class Mtrg < Formula
  desc "Dependency-free per-hop latency and packet-loss monitor with a live timeline"
  homepage "https://github.com/Railander/MTRgraph"
  version "${version}"
  license all_of: ["GPL-2.0-only", "OFL-1.1"]

  on_linux do
    on_intel do
      url "https://github.com/Railander/MTRgraph/releases/download/v${version}/MTRgraph-linux-x86_64.tar.gz"
      sha256 "${linux_sha}"
    end

    on_arm do
      url "https://github.com/Railander/MTRgraph/archive/refs/tags/v${version}.tar.gz"
      sha256 "${source_sha}"
      depends_on "rust" => :build
    end
  end

  def install
    if Hardware::CPU.intel?
      bin.install "mtrg"
      man1.install "mtrg.1"
      doc.install "LICENSE", "NOTICE", "README.md"
      (doc/"fonts").install "fonts/NOTICE.md", "fonts/LICENSE-Monaspace.txt"
    else
      system "cargo", "build", "--release", "--locked", "--offline"
      bin.install "target/release/mtrg"
      man1.install "docs/mtrg.1"
      doc.install "LICENSE", "NOTICE", "README.md"
      (doc/"fonts").install "assets/fonts/NOTICE.md", "assets/fonts/LICENSE-Monaspace.txt"
    end
  end

  test do
    assert_match "mtrg", shell_output("#{bin}/mtrg --version")
    output = shell_output("#{bin}/mtrg --demo --headless --duration-secs 1")
    assert_match "final: state=STOPPED", output
  end
end
EOF

echo "rendered: $out_file"
