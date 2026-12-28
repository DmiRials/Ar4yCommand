#!/bin/sh
set -eu

die() {
    printf 'generate-checksums: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 1 ] || die 'usage: generate-checksums.sh DIRECTORY'
[ -d "$1" ] || die "not a directory: $1"

directory=$(CDPATH= cd -- "$1" && pwd -P)
manifest="$directory/SHA256SUMS"
[ ! -L "$manifest" ] || die 'refusing to replace a SHA256SUMS symlink'

tmp=$(mktemp "${TMPDIR:-/tmp}/ar4y-checksums.XXXXXX")
names=$(mktemp "${TMPDIR:-/tmp}/ar4y-checksum-names.XXXXXX")
trap 'rm -f -- "$tmp" "$names"' EXIT HUP INT TERM

find "$directory" -mindepth 1 -maxdepth 1 -type f ! -name SHA256SUMS \
    -printf '%f\n' | LC_ALL=C sort >"$names"
[ -s "$names" ] || die 'no release files found'

while IFS= read -r name; do
    case "$name" in
        ''|.*|*[!A-Za-z0-9._+-]*) die "unsafe release file name: $name" ;;
    esac
done <"$names"

(
    cd -- "$directory"
    while IFS= read -r name; do
        sha256sum -- "$name"
    done <"$names"
) >"$tmp"

mv -f -- "$tmp" "$manifest"
trap 'rm -f -- "$names"' EXIT HUP INT TERM
