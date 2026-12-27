#!/usr/bin/env bash
# Prints the Homebrew formula Formula/pinax.rb of GravionLabs/homebrew-tap for a stable release.
#
# usage: homebrew-formula.sh <version> <checksums>
#
# <checksums> is a file with a line `<sha256>  pinax-<target>.tar.gz` for each of the four targets below: the .sha256
# files of the release, concatenated. Other lines are ignored. The job `homebrew` of release.yml writes the output
# into the tap; tested by homebrew-formula.test.sh.
set -euo pipefail

usage="usage: homebrew-formula.sh <version> <checksums>"
version=${1:?$usage}
checksums=${2:?$usage}

[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || {
  echo "not a stable version: '$version'" >&2
  exit 1
}
[ -f "$checksums" ] || {
  echo "no such file: $checksums" >&2
  exit 1
}

sha256_of() { # <target>
  local archive="pinax-$1.tar.gz" sha
  # Two lines for one archive give a value with a line break, which the pattern refuses.
  sha=$(awk -v archive="$archive" '$2 == archive { print $1 }' "$checksums")
  [[ $sha =~ ^[0-9a-f]{64}$ ]] || {
    echo "no single valid sha256 of $archive: '$sha'" >&2
    exit 1
  }
  echo "$sha"
}

macos_arm=$(sha256_of aarch64-apple-darwin)
macos_intel=$(sha256_of x86_64-apple-darwin)
linux_arm=$(sha256_of aarch64-unknown-linux-gnu)
linux_intel=$(sha256_of x86_64-unknown-linux-gnu)

cat << EOF
class Pinax < Formula
  desc "Local read mirror of GitHub issues for coding agents"
  homepage "https://gravionlabs.github.io/pinax/"
  license any_of: ["Apache-2.0", "MIT"]

  on_macos do
    on_arm do
      url "https://github.com/GravionLabs/pinax/releases/download/v$version/pinax-aarch64-apple-darwin.tar.gz"
      sha256 "$macos_arm"
    end
    on_intel do
      url "https://github.com/GravionLabs/pinax/releases/download/v$version/pinax-x86_64-apple-darwin.tar.gz"
      sha256 "$macos_intel"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/GravionLabs/pinax/releases/download/v$version/pinax-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "$linux_arm"
    end
    on_intel do
      url "https://github.com/GravionLabs/pinax/releases/download/v$version/pinax-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "$linux_intel"
    end
  end

  def install
    bin.install "pinax"
    # For bash, zsh and fish, the default shells.
    generate_completions_from_executable(bin/"pinax", "completions")
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/pinax --version")
  end
end
EOF
