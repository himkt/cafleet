#!/bin/sh
set -eu

export CGO_ENABLED=0 GOTOOLCHAIN=local
destination=${1:-target/release/cafleet}
parent=$(dirname "$destination")
scratch=$(mktemp -d)
staged=
trap 'rm -rf "$scratch"; if [ -n "$staged" ]; then rm -f "$staged"; fi' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

go build -trimpath -buildvcs=false -o "$scratch/cafleet" ./cmd/cafleet

if [ -d "$destination" ]; then
    printf 'Expected an executable path, found a directory: %s\n' "$destination" >&2
    exit 1
fi
mkdir -p "$parent"
staged=$(mktemp "$parent/.cafleet.XXXXXX")
install -m 755 "$scratch/cafleet" "$staged"
mv -f "$staged" "$destination"
staged=
