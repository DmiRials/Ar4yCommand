#!/bin/sh
set -eu

die() {
    printf 'verify-checksums: %s\n' "$*" >&2
    exit 1
}

[ "$#" -eq 1 ] || die 'usage: verify-checksums.sh DIRECTORY'
[ -d "$1" ] || die "not a directory: $1"

directory=$(CDPATH= cd -- "$1" && pwd -P)
manifest="$directory/SHA256SUMS"
[ -f "$manifest" ] || die 'SHA256SUMS is missing'
[ ! -L "$manifest" ] || die 'SHA256SUMS must not be a symbolic link'
[ -s "$manifest" ] || die 'SHA256SUMS is empty'

tmp=$(mktemp -d "${TMPDIR:-/tmp}/ar4y-verify-checksums.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT HUP INT TERM
validated="$tmp/validated"
expected_names="$tmp/expected-names"
actual_names="$tmp/actual-names"

LC_ALL=C awk '
function reject(message) {
    printf "verify-checksums: line %d: %s\n", NR, message > "/dev/stderr"
    exit 1
}
{
    line = $0
    if (length(line) < 67) reject("invalid manifest line")
    hash = substr(line, 1, 64)
    if (length(hash) != 64 || hash !~ /^[0-9a-f]+$/) {
        reject("hash must contain exactly 64 lower-case hex digits")
    }
    if (substr(line, 65, 2) != "  ") {
        reject("hash and file name must be separated by two spaces")
    }
    name = substr(line, 67)
    if (name !~ /^[A-Za-z0-9][A-Za-z0-9._+-]*$/) {
        reject("unsafe or unsupported file name")
    }
    if (name == "SHA256SUMS") reject("manifest must not list itself")
    if (seen[name]++) reject("duplicate file name")
    print hash, name
}
' "$manifest" >"$validated"

LC_ALL=C awk '{ print $2 }' "$validated" | LC_ALL=C sort >"$expected_names"
find "$directory" -mindepth 1 -maxdepth 1 ! -name SHA256SUMS \
    -printf '%f\n' | LC_ALL=C sort >"$actual_names"

if ! cmp -s "$expected_names" "$actual_names"; then
    diff -u "$expected_names" "$actual_names" >&2 || :
    die 'manifest does not exactly match the release directory'
fi

while IFS=' ' read -r expected name; do
    path="$directory/$name"
    [ -f "$path" ] || die "missing file: $name"
    [ ! -L "$path" ] || die "symbolic links are not allowed: $name"
    actual=$(sha256sum -- "$path")
    actual=${actual%% *}
    [ "$actual" = "$expected" ] || die "checksum mismatch: $name"
done <"$validated"

printf 'Checksums verified for %s files.\n' "$(wc -l <"$validated" | tr -d ' ')"
