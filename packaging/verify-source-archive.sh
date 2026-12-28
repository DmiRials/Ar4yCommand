#!/bin/sh
set -eu

scripts=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/ar4y-source-repro.XXXXXX")
trap 'rm -rf -- "$work"' EXIT HUP INT TERM

sh "$scripts/build-source-archive.sh" "$work/first.tar.gz"
sh "$scripts/build-source-archive.sh" "$work/second.tar.gz"
gzip -t "$work/first.tar.gz"
gzip -t "$work/second.tar.gz"
[ -s "$work/first.tar.gz" ] || {
    printf 'verify-source-archive: archive is empty\n' >&2
    exit 1
}
cmp "$work/first.tar.gz" "$work/second.tar.gz"
printf 'Source archive is byte-for-byte reproducible.\n'
