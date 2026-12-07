#!/bin/sh
# Audit the crate's unsafe surface.
#
# Scans every Rust source under `src/` and `tests/` (relative to the repository
# root, or to MTRG_UNSAFE_ROOT for a synthetic tree) and fails when:
#   - an `unsafe` token appears in a file outside the allowlist;
#   - an `unsafe` token in an allowlisted file has no `SAFETY:` comment on its
#     line or within the five preceding lines.
#
# Detection is token-based, not line-pattern-based: comments and all string /
# char / raw-string literals are blanked first (with newlines preserved, so
# reported line numbers match the original file), then every `\bunsafe\b`
# token is checked. This catches `unsafe` split from its block by a newline,
# attribute-prefixed `unsafe fn`, and macro-token uses. `unsafe_code` is not a
# match because `_` is a word character.
#
# MTRG_UNSAFE_ROOT overrides the scanned repository root (used by the hermetic
# tests in tests/platform_unsafe.rs).

set -eu

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=${MTRG_UNSAFE_ROOT:-"$script_dir/.."}
root=${root%/}

if [ ! -d "$root" ]; then
    echo "check-unsafe: scan root does not exist: $root" >&2
    exit 1
fi

if ! command -v perl >/dev/null 2>&1; then
    echo "check-unsafe: perl is required to strip comments and literals" >&2
    exit 1
fi

file_list=$(mktemp)
trap 'rm -f "$file_list"' EXIT HUP INT TERM

{
    for subtree in src tests; do
        if [ -d "$root/$subtree" ]; then
            find "$root/$subtree" -type f -name '*.rs' -print
        fi
    done
    if [ -f "$root/build.rs" ]; then
        printf '%s\n' "$root/build.rs"
    fi
} | LC_ALL=C sort >"$file_list"

if [ ! -s "$file_list" ]; then
    echo "check-unsafe: no Rust sources found under $root/src or $root/tests" >&2
    exit 1
fi

violations=0
while IFS= read -r file; do
    relative=${file#"$root"/}
    case "$relative" in
        src/probe/linux.rs | src/probe/windows.rs | src/platform/win32.rs | src/platform/x11.rs | src/platform/sys.rs)
            allowed=1
            ;;
        *)
            allowed=0
            ;;
    esac

    if ! report=$(perl - "$file" "$relative" "$allowed" <<'PERL'
use strict;
use warnings;

my ($path, $relative, $allowed) = @ARGV;
open my $fh, '<', $path or die "check-unsafe: cannot read $path: $!\n";
local $/;
my $raw = <$fh>;
close $fh;

my @original = split /\n/, $raw, -1;

# Blank every character except newlines, so line numbers are preserved.
sub blanked {
    my ($text) = @_;
    $text =~ s/[^\n]/ /g;
    return $text;
}

# Return the length of a char literal starting at $index, or 0 when the quote
# is a lifetime rather than a character literal.
sub char_literal_length {
    my ($src, $index) = @_;
    my $n = length $src;
    my $next = substr($src, $index + 1, 1);
    my $end;

    if ($next eq '\\') {
        my $j = $index + 2;
        my $escape = substr($src, $j, 1);
        if ($escape eq 'u' && substr($src, $j + 1, 1) eq '{') {
            my $close = index($src, '}', $j + 2);
            return 0 if $close < 0;
            $j = $close + 1;
        } elsif ($escape eq 'x') {
            $j += 3;
        } elsif ($escape ne '' && $escape ne "\n") {
            $j += 1;
        } else {
            return 0;
        }
        $end = $j;
    } else {
        # Exactly one Unicode scalar value (one ASCII byte or one UTF-8
        # sequence) followed immediately by the closing quote.
        return 0 unless substr($src, $index) =~ /\A'(?:[\xC2-\xF4][\x80-\xBF]{1,3}|[^\\'\n])'/;
        $end = $index + length($&) - 1;
    }

    return 0 if $end >= $n || substr($src, $end, 1) ne "'";
    return $end - $index + 1;
}

my $code = '';
my $comments = '';
my $n = length $raw;
my $i = 0;

while ($i < $n) {
    my $c = substr($raw, $i, 1);

    # Line comment.
    if ($c eq '/' && substr($raw, $i + 1, 1) eq '/') {
        my $end = index($raw, "\n", $i);
        $end = $n if $end < 0;
        my $chunk = substr($raw, $i, $end - $i);
        $code .= blanked($chunk);
        $comments .= $chunk;
        $i = $end;
        next;
    }

    # Block comment (Rust block comments nest).
    if ($c eq '/' && substr($raw, $i + 1, 1) eq '*') {
        my $depth = 1;
        my $j = $i + 2;
        while ($j < $n && $depth > 0) {
            if (substr($raw, $j, 2) eq '/*') {
                $depth += 1;
                $j += 2;
            } elsif (substr($raw, $j, 2) eq '*/') {
                $depth -= 1;
                $j += 2;
            } else {
                $j += 1;
            }
        }
        my $chunk = substr($raw, $i, $j - $i);
        $code .= blanked($chunk);
        $comments .= $chunk;
        $i = $j;
        next;
    }

    # Raw string, including byte/raw (`br`), legacy `rb`, and C (`cr`) forms
    # with any number of `#` delimiters.
    pos($raw) = $i;
    if ($raw =~ /\G(?:br|rb|cr|r)(#*)"/) {
        my $hashes = $1;
        my $opening = length($&);
        my $closing = '"' . $hashes;
        my $end = index($raw, $closing, $i + $opening);
        $end = $n - length($closing) if $end < 0;
        my $stop = $end + length($closing);
        $stop = $n if $stop > $n;
        my $chunk = substr($raw, $i, $stop - $i);
        $code .= blanked($chunk);
        $comments .= blanked($chunk);
        $i = $stop;
        next;
    }

    # Normal string (also covers `b"..."` and `c"..."`: the prefix byte is
    # ordinary code and the quote starts this branch).
    if ($c eq '"') {
        my $j = $i + 1;
        while ($j < $n) {
            my $d = substr($raw, $j, 1);
            if ($d eq '\\') {
                $j += 2;
                next;
            }
            $j += 1;
            last if $d eq '"';
        }
        $j = $n if $j > $n;
        my $chunk = substr($raw, $i, $j - $i);
        $code .= blanked($chunk);
        $comments .= blanked($chunk);
        $i = $j;
        next;
    }

    # Character literal, unless this is a lifetime such as `'a`.
    if ($c eq "'") {
        my $length = char_literal_length($raw, $i);
        if ($length > 0) {
            my $chunk = substr($raw, $i, $length);
            $code .= blanked($chunk);
            $comments .= blanked($chunk);
            $i += $length;
            next;
        }
    }

    $code .= $c;
    $comments .= ($c eq "\n" ? "\n" : ' ');
    $i += 1;
}

my @stripped = split /\n/, $code, -1;
my @comment_lines = split /\n/, $comments, -1;
my $problems = '';

for my $index (0 .. $#stripped) {
    my $line_number = $index + 1;
    my $line = $stripped[$index];
    my $reported = 0;

    # Every `unsafe` token on the line, wherever it appears (block, item,
    # attribute payload, macro argument).
    while ($line =~ /\bunsafe\b/g) {
        next if $reported;
        $reported = 1;

        if (!$allowed) {
            $problems .= "$relative:$line_number: unsafe outside the allowlist\n";
            next;
        }

        my $first = $line_number - 5;
        $first = 1 if $first < 1;
        my $found = 0;
        for my $near ($first .. $line_number) {
            if (($comment_lines[$near - 1] // '') =~ /SAFETY:/) {
                $found = 1;
                last;
            }
        }
        if (!$found) {
            $problems .= "$relative:$line_number: unsafe without a nearby SAFETY: comment\n";
        }
    }
}

print $problems;
PERL
); then
        echo "check-unsafe: scanner failed for $file" >&2
        exit 1
    fi

    if [ -n "$report" ]; then
        printf '%s\n' "$report" >&2
        violations=$((violations + 1))
    fi
done <"$file_list"

if [ "$violations" -ne 0 ]; then
    echo "check-unsafe: $violations file(s) failed the audit" >&2
    exit 1
fi

echo "check-unsafe: ok (unsafe confined to the allowlist, every block documented)"
