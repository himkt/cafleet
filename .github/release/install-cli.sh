#!/bin/sh
set -eu

export GOTOOLCHAIN=local
bin=$(go env GOBIN)
if [ -z "$bin" ]; then
    gopath=$(go env GOPATH)
    first=${gopath%%:*}
    if [ -z "$first" ]; then
        printf 'Expected a configured GOBIN or a first GOPATH entry\n' >&2
        exit 1
    fi
    bin=${first%/}/bin
fi
case "$bin" in
    /*) ;;
    *) printf 'Expected an absolute Go bin directory: %s\n' "$bin" >&2; exit 1 ;;
esac
exec sh .github/release/build-cli.sh "$bin/cafleet"
