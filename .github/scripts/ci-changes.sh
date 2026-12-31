#!/usr/bin/env bash
# Which jobs of .github/workflows/ci.yml run, as lines for $GITHUB_OUTPUT. Tests: ci-changes.test.sh.
#
#   systems   the runners of the Rust jobs as JSON, [] for none
#
# Only a pull request is selected: its checkout is the merge commit, so the files that changed since the first parent of
# HEAD decide. A push, a run by hand, a release and the label `ci:all-systems` (ACTION=labeled) run everything.
# Environment: EVENT (github.event_name), ACTION (github.event.action), HEAD_REF (github.head_ref).
set -euo pipefail

linux='["ubuntu-latest"]'
all='["ubuntu-latest","macos-latest","windows-latest"]'

# What no Rust job reads. Any other file runs them, also a new one that nobody listed here. AGENTS.md and
# docs/agents-md-refs/ are not in it: a test checks the size of the first and that the second does not exist.
no_rust='^(docs/(adr/|[^/]+$)|site/|\.agents/|(README|CHANGELOG)\.md$|LICENSE-|cliff\.toml$|GitVersion\.yml$|\.nvmrc$|\.gitignore$|\.github/(renovate|zizmor)|\.github/workflows/(all-systems-label|issues|pages|pr-checks|release|release-binaries|release-branch)\.yml$|\.github/scripts/(homebrew-formula|set-version)\.)'
# Files that concern every system.
every_system='^(.*/)?Cargo\.(toml|lock)$|^rust-toolchain\.toml$|^\.cargo/|^\.github/workflows/ci\.yml$|^\.github/scripts/ci-changes\.sh$'
# Code that differs per system: the changed function, with its attributes, has a condition for a system.
platform='cfg(_attr)?!?[[:space:]]*\([^];{}]*\b(windows|unix|target_os|target_family)\b'

if [ "${EVENT:-}" != pull_request ] || [ "${ACTION:-}" = labeled ]; then
  printf '%s\n' "systems=$all"
  exit 0
fi

# A moved file counts with both names.
files=$(git diff --name-only --no-renames HEAD^1 HEAD)
# The bodies of the changed functions (-W), found by the rules for Rust.
attributes=$(mktemp)
trap 'rm -f "$attributes"' EXIT
echo '*.rs diff=rust' > "$attributes"
# git ends a body before the next `fn`, so with the attributes of that one: what follows the last `}` of a hunk
# unchanged does not count.
functions=$(git -c core.attributesFile="$attributes" diff -W --no-renames HEAD^1 HEAD -- '*.rs' | awk '
  /^(@@|diff |index |--- |\+\+\+ )/ { held = ""; after = 0; next }
  /^[+-]/ { printf "%s %s", held, $0; held = ""; after = 0; next }
  /^ [[:space:]]*}/ { printf "%s %s", held, $0; held = ""; after = 1; next }
  after { held = held " " $0; next }
  { printf " %s", $0 }
')

systems=$linux
if [ -z "$files" ] || ! grep -qvE "$no_rust" <<< "$files"; then
  systems='[]'
elif [ "${HEAD_REF:-}" = release/next ] || [[ "${HEAD_REF:-}" == partition/release-* ]]; then
  # The release pull request holds everything since the last release. Its commit was tested on every system by the push
  # to the release branch, and the release tests the merged one again before it publishes.
  systems=$linux
elif grep -qE "$every_system" <<< "$files" || grep -qE "$platform" <<< "$functions"; then
  systems=$all
fi
printf '%s\n' "systems=$systems"
