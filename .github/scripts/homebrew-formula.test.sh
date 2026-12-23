#!/usr/bin/env bash
# Tests homebrew-formula.sh: run `bash .github/scripts/homebrew-formula.test.sh` (needs ruby). Run by ci.yml.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/homebrew-formula.sh"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/homebrew-formula.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
failures=0

ok() { echo "ok   $1"; }
fail() {
  echo "FAIL $1"
  failures=$((failures + 1))
}

accepts() { # <name> <checksums>: prints the expected formula
  if bash "$script" 1.2.3 "$2" > "$tmp/pinax.rb" && diff -u "$here/homebrew-formula.expected.rb" "$tmp/pinax.rb"; then
    ok "$1"
  else
    fail "$1"
  fi
}

refuses() { # <name> <part of the message> <argument...>: fails with the message and prints no formula
  local name=$1 message=$2
  shift 2
  if bash "$script" "$@" > "$tmp/out" 2> "$tmp/err"; then
    fail "$name (accepted)"
  elif [ -s "$tmp/out" ]; then
    fail "$name (printed a formula)"
  elif ! grep -qF -- "$message" "$tmp/err"; then
    fail "$name (message: $(cat "$tmp/err"))"
  else
    ok "$name"
  fi
}

sums="$tmp/sums"
cat > "$sums" << 'EOF'
1111111111111111111111111111111111111111111111111111111111111111  pinax-aarch64-apple-darwin.tar.gz
2222222222222222222222222222222222222222222222222222222222222222  pinax-x86_64-apple-darwin.tar.gz
3333333333333333333333333333333333333333333333333333333333333333  pinax-aarch64-unknown-linux-gnu.tar.gz
4444444444444444444444444444444444444444444444444444444444444444  pinax-x86_64-unknown-linux-gnu.tar.gz
EOF

accepts "prints the expected formula" "$sums"
if ruby -c "$tmp/pinax.rb" > /dev/null; then ok "is valid Ruby"; else fail "is valid Ruby"; fi

{
  sed -n '4p;3p;2p;1p' "$sums"
  echo "5555555555555555555555555555555555555555555555555555555555555555  pinax-x86_64-pc-windows-msvc.zip"
} > "$tmp/other-order"
accepts "takes the checksums by archive name, not by position" "$tmp/other-order"

for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu; do
  archive="pinax-$target.tar.gz"
  grep -vF "$archive" "$sums" > "$tmp/missing"
  refuses "refuses a missing checksum of $target" "$archive" 1.2.3 "$tmp/missing"
  sed "s/^\(.\{63\}\).  $archive\$/\1  $archive/" "$sums" > "$tmp/short"
  refuses "refuses a short checksum of $target" "$archive" 1.2.3 "$tmp/short"
done
sed 's/^1/g/' "$sums" > "$tmp/not-hex"
refuses "refuses a checksum that is not hexadecimal" pinax-aarch64-apple-darwin.tar.gz 1.2.3 "$tmp/not-hex"
cat "$sums" "$sums" > "$tmp/twice"
refuses "refuses two checksums of one archive" pinax-aarch64-apple-darwin.tar.gz 1.2.3 "$tmp/twice"
: > "$tmp/empty"
refuses "refuses an empty file" pinax-aarch64-apple-darwin.tar.gz 1.2.3 "$tmp/empty"
refuses "refuses a file that does not exist" "no such file" 1.2.3 "$tmp/none"

refuses "refuses a release candidate" "not a stable version" 1.2.3-rc.1 "$sums"
refuses "refuses a tag as version" "not a stable version" v1.2.3 "$sums"
refuses "refuses a version with Ruby code" "not a stable version" '1.2.3"; system "id' "$sums"
refuses "refuses a call without checksums" usage 1.2.3
refuses "refuses a call without arguments" usage

((failures == 0)) || {
  echo "$failures failed"
  exit 1
}
echo "all passed"
