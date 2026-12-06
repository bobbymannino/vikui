#!/usr/bin/env bash
# Bump the workspace version, update Cargo.lock, commit it and tag the commit.
#
# Usage: scripts/bump-version.sh <major|minor|patch|X.Y.Z>
set -euo pipefail

usage() {
    echo "usage: $0 <major|minor|patch|X.Y.Z>" >&2
    exit 1
}

[[ $# -eq 1 ]] || usage

root="$(git rev-parse --show-toplevel)"
cd "$root"

if [[ -n "$(git status --porcelain)" ]]; then
    echo "error: working tree is not clean; commit or stash first" >&2
    exit 1
fi

# The version under [workspace.package].
current="$(awk '
    /^\[/ { in_package = ($0 == "[workspace.package]") }
    in_package && /^version *= *"/ { gsub(/.*= *"|".*/, ""); print; exit }
' Cargo.toml)"
if [[ ! "$current" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
    echo "error: couldn't read the version from Cargo.toml (got '$current')" >&2
    exit 1
fi
major="${BASH_REMATCH[1]}" minor="${BASH_REMATCH[2]}" patch="${BASH_REMATCH[3]}"

case "$1" in
    major) next="$((major + 1)).0.0" ;;
    minor) next="$major.$((minor + 1)).0" ;;
    patch) next="$major.$minor.$((patch + 1))" ;;
    *)
        [[ "$1" =~ ^v?[0-9]+\.[0-9]+\.[0-9]+$ ]] || usage
        next="${1#v}"
        ;;
esac

if [[ "$next" == "$current" ]]; then
    echo "error: already at $current" >&2
    exit 1
fi

if git rev-parse --quiet --verify "refs/tags/v$next" > /dev/null; then
    echo "error: tag v$next already exists" >&2
    exit 1
fi

# Replace only the [workspace.package] version.
awk -v next_version="$next" '
    /^\[/ { in_package = ($0 == "[workspace.package]") }
    in_package && !done && /^version *= *"/ {
        sub(/"[^"]*"/, "\"" next_version "\""); done = 1
    }
    { print }
' Cargo.toml > Cargo.toml.tmp
mv Cargo.toml.tmp Cargo.toml

# Update the workspace crates' versions in Cargo.lock, nothing else.
cargo update --workspace --quiet

git add Cargo.toml Cargo.lock
git commit --quiet -m "chore: bump to v$next"
git tag "v$next"

echo "Bumped $current -> $next, committed and tagged v$next."
echo "To release: git push origin HEAD v$next"
