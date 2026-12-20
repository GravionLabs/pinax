#!/usr/bin/env bash
# Writes the released version into the workspace Cargo.toml (and Cargo.lock) so a build of the release tag reports it
# (`pinax --version`). Usage: VERSION=1.2.3 .github/scripts/set-version.sh  (or: .github/scripts/set-version.sh 1.2.3)
# Run by versioning/gh-release (input version-command) of GravionLabs/ci from the repository root.
set -euo pipefail

VERSION="${1:-${VERSION:-}}"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-(rc|beta)\.[0-9]+)?$ ]] || { echo "unexpected version: '$VERSION'" >&2; exit 1; }
[ -f Cargo.toml ] || { echo "Cargo.toml not found; run from the repository root" >&2; exit 1; }

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
awk -v ver="$VERSION" '
  /^\[/ { section = $0 }
  section == "[workspace.package]" && /^version[[:space:]]*=/ { sub(/"[^"]*"/, "\"" ver "\""); n++ }
  { print }
  END { if (n != 1) { print "no single version in [workspace.package]" > "/dev/stderr"; exit 1 } }
' Cargo.toml > "$tmp"
cat "$tmp" > Cargo.toml

rustup toolchain install --no-self-update
cargo update --workspace --offline || cargo update --workspace
echo "version set to $VERSION"
