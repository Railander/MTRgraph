#!/usr/bin/env bash
# Build a GPG-signed static APT + RPM repository tree for GitHub Pages.
# Includes Edge Case #3 guard: checks GPG key expiration and emits a GitHub Actions
# warning when < 180 days remain (or fails cleanly if already expired).

set -euo pipefail

usage() {
    cat <<'EOF'
usage: packaging/build-pages-repo.sh \
    --dist-dir <dir> --out-dir <dir> --version <X.Y.Z> \
    --gpg-key-id <fpr> [--base-url <url>]
EOF
}

dist_dir=""
out_dir=""
version=""
gpg_key_id=""
base_url="https://railander.github.io/MTRgraph"

require_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "build-pages-repo: option requires an argument: $1" >&2
        usage >&2
        exit 2
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --dist-dir) require_arg "$@"; dist_dir=$2; shift 2 ;;
        --out-dir) require_arg "$@"; out_dir=$2; shift 2 ;;
        --version) require_arg "$@"; version=$2; shift 2 ;;
        --gpg-key-id) require_arg "$@"; gpg_key_id=$2; shift 2 ;;
        --base-url) require_arg "$@"; base_url=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "build-pages-repo: unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$dist_dir" ] || [ -z "$out_dir" ] || [ -z "$version" ] || [ -z "$gpg_key_id" ]; then
    usage >&2
    exit 2
fi

# --- Edge Case #3: GPG signing key expiration check ---
check_gpg_expiry() {
    local fpr=$1
    local expiry now remaining_days
    expiry=$(gpg --with-colons --list-keys "$fpr" \
        | awk -F: '$1 == "pub" {print $7; exit}')
    if [ -z "$expiry" ]; then
        echo "GPG signing key ${fpr}: no expiration set (auto-renew free)."
        return 0
    fi
    now=$(date +%s)
    remaining_days=$(( (expiry - now) / 86400 ))
    if [ "$remaining_days" -le 0 ]; then
        echo "::error::GPG signing key ${fpr} has EXPIRED (${remaining_days} days). Rotate APT_RPM_GPG_PRIVATE_KEY." >&2
        exit 1
    elif [ "$remaining_days" -le 180 ]; then
        echo "::warning::GPG signing key ${fpr} expires in ${remaining_days} days. Plan a key rotation before expiry."
    else
        echo "GPG signing key ${fpr}: valid for ${remaining_days} more days."
    fi
}

check_gpg_expiry "$gpg_key_id"

deb_file=$(find "$dist_dir" -maxdepth 1 -name 'mtrg_*_amd64.deb' | head -n 1)
rpm_file=$(find "$dist_dir" -maxdepth 1 -name 'mtrg-*.x86_64.rpm' | head -n 1)
if [ -z "$deb_file" ] || [ -z "$rpm_file" ]; then
    echo "build-pages-repo: expected .deb and .rpm inside $dist_dir" >&2
    exit 1
fi

rm -rf "$out_dir"
mkdir -p "$out_dir/apt/pool/main/m/mtrg" \
         "$out_dir/apt/dists/stable/main/binary-amd64" \
         "$out_dir/rpm/x86_64"

# Export public key
gpg --batch --yes --armor --export "$gpg_key_id" > "$out_dir/gpg.asc"

# --- 1. APT repository ---
cp "$deb_file" "$out_dir/apt/pool/main/m/mtrg/"
(
    cd "$out_dir/apt"
    dpkg-scanpackages --arch amd64 pool/ > dists/stable/main/binary-amd64/Packages
    gzip -9n -k -f dists/stable/main/binary-amd64/Packages

    release_file="dists/stable/Release"
    {
        echo "Origin: MTRgraph"
        echo "Label: MTRgraph"
        echo "Suite: stable"
        echo "Codename: stable"
        echo "Version: ${version}"
        echo "Architectures: amd64"
        echo "Components: main"
        echo "Description: MTRgraph official APT repository"
        echo "Date: $(LC_ALL=C date -Ru)"
        echo "SHA256:"
        for f in main/binary-amd64/Packages main/binary-amd64/Packages.gz; do
            full="dists/stable/$f"
            hash=$(sha256sum "$full" | awk '{print $1}')
            size=$(wc -c < "$full" | tr -d ' ')
            printf ' %s %16s %s\n' "$hash" "$size" "$f"
        done
    } > "$release_file"

    gpg --batch --yes --pinentry-mode loopback -abs -u "$gpg_key_id" \
        -o dists/stable/Release.gpg "$release_file"
    gpg --batch --yes --pinentry-mode loopback --clearsign -u "$gpg_key_id" \
        -o dists/stable/InRelease "$release_file"
)

# --- 2. RPM repository ---
cp "$rpm_file" "$out_dir/rpm/x86_64/"
rpm_macros=""
trap 'rm -f "${rpm_macros:-}"' EXIT HUP INT TERM

rpm_gpgcheck=0
if command -v rpmsign >/dev/null 2>&1; then
    rpm_macros=$(mktemp)
    cat > "$rpm_macros" <<EOF
%_signature gpg
%_gpg_name ${gpg_key_id}
%__gpg /usr/bin/gpg
%__gpg_sign_cmd %{__gpg} --batch --no-verbose --no-armor --pinentry-mode loopback -u "%{_gpg_name}" -sbo %{__signature_filename} --digest-algo sha256 %{__plaintext_filename}
EOF
    if rpmsign --macros="/usr/lib/rpm/macros:${rpm_macros}" --addsign "$out_dir/rpm/x86_64/$(basename "$rpm_file")"; then
        rpm_gpgcheck=1
    else
        echo "::warning::rpmsign failed; falling back to repo_gpgcheck=1 only" >&2
    fi
    rm -f "$rpm_macros"
    rpm_macros=""
fi
(
    cd "$out_dir/rpm/x86_64"
    createrepo_c --quiet .
    gpg --batch --yes --pinentry-mode loopback --detach-sign --armor -u "$gpg_key_id" \
        repodata/repomd.xml
)

cat > "$out_dir/mtrg.repo" <<EOF
[mtrg]
name=MTRgraph
baseurl=${base_url}/rpm/x86_64/
enabled=1
gpgcheck=${rpm_gpgcheck}
repo_gpgcheck=1
gpgkey=${base_url}/gpg.asc
EOF

# --- 3. Static landing page ---
cat > "$out_dir/index.html" <<EOF
<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>MTRgraph Linux Repositories</title>
<style>
  body { font-family: system-ui, -apple-system, sans-serif; max-width: 780px; margin: 2rem auto; padding: 0 1rem; background: #0f1117; color: #e6edf3; line-height: 1.5; }
  a { color: #58a6ff; }
  pre { background: #161b22; border: 1px solid #30363d; border-radius: 6px; padding: 1rem; overflow-x: auto; }
  code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9rem; }
  h1, h2 { border-bottom: 1px solid #21262d; padding-bottom: 0.3rem; }
</style>
</head>
<body>
<h1>MTRgraph Linux Repositories (v${version})</h1>
<p>Automated signed APT and RPM repositories for <a href="https://github.com/Railander/MTRgraph">MTRgraph</a>.</p>

<h2>Debian / Ubuntu (APT)</h2>
<pre><code>curl -fsSL ${base_url}/gpg.asc | sudo gpg --dearmor -o /usr/share/keyrings/mtrg.gpg
echo "deb [arch=amd64 signed-by=/usr/share/keyrings/mtrg.gpg] ${base_url}/apt stable main" | sudo tee /etc/apt/sources.list.d/mtrg.list
sudo apt update &amp;&amp; sudo apt install mtrg</code></pre>

<h2>Fedora / RHEL / openSUSE (DNF)</h2>
<pre><code>sudo curl -fsSL ${base_url}/mtrg.repo -o /etc/yum.repos.d/mtrg.repo
sudo dnf install mtrg</code></pre>

<h2>Arch Linux (AUR)</h2>
<pre><code>yay -S mtrg</code></pre>

<h2>Homebrew (Linux)</h2>
<pre><code>brew install railander/tap/mtrg</code></pre>

<h2>Cargo</h2>
<pre><code>cargo install mtrg</code></pre>
</body>
</html>
EOF

touch "$out_dir/.nojekyll"
echo "built pages repo at: $out_dir"
