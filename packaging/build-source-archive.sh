#!/bin/sh
set -eu

die() {
    printf 'build-source-archive: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 1 ] || die 'usage: build-source-archive.sh OUTPUT'
output=$1
case "$output" in
    /*) ;;
    *) output=$(pwd)/$output ;;
esac

scripts=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
repository=$(CDPATH= cd -- "$scripts/.." && pwd -P)
version=$(sed -n 's/^version = "\([0-9][0-9.]*\)"/\1/p' \
    "$repository/Cargo.toml" | head -n 1)
[ -n "$version" ] || die 'project version not found'

output_dir=$(dirname -- "$output")
[ -d "$output_dir" ] || die "output directory does not exist: $output_dir"

tar_tmp=$(mktemp "${TMPDIR:-/tmp}/ar4y-source.XXXXXX.tar")
output_tmp=$(mktemp "$output.tmp.XXXXXX")
trap 'rm -f -- "$tar_tmp" "$output_tmp"' EXIT HUP INT TERM

git -C "$repository" archive --format=tar \
    --prefix="ar4ycommander-$version/" HEAD >"$tar_tmp"
gzip -n -9 -c "$tar_tmp" >"$output_tmp"
mv -f -- "$output_tmp" "$output"
trap 'rm -f -- "$tar_tmp"' EXIT HUP INT TERM
