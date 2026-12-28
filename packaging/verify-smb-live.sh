#!/bin/sh
# Opt-in live smoke test for SMB/Synology mounts through GVfs.
#
# The test is skipped unless AR4Y_SMB_TEST_URI is set. It never runs in CI.
#
# Required:
#   AR4Y_SMB_TEST_URI          reachable smb:// URI (may contain test credentials)
#   AR4Y_SMB_UNREACHABLE_URI   smb:// URI of an unreachable host/share
# Optional:
#   AR4Y_SMB_EXPECT_FOLDERS    space-separated folder names expected in the root listing
#   AR4Y_SMB_ANONYMOUS=1       pass --anonymous to gio mount
#   AR4Y_SMB_SKIP_UNMOUNT=1    keep the test share mounted after the checks
#   AR4Y_SMB_TIMEOUT=60        per-command timeout in seconds
set -eu

say() {
    printf 'SMB live test: %s\n' "$*"
}

fail() {
    printf 'SMB live test: FAIL: %s\n' "$*" >&2
    exit 1
}

if [ -z "${AR4Y_SMB_TEST_URI:-}" ]; then
    say "skipped (AR4Y_SMB_TEST_URI is not set)"
    exit 0
fi

[ -n "${AR4Y_SMB_UNREACHABLE_URI:-}" ] || fail "AR4Y_SMB_UNREACHABLE_URI is required"
command -v gio >/dev/null 2>&1 || fail "gio (glib2) is required"
command -v timeout >/dev/null 2>&1 || fail "timeout (coreutils) is required"

case "$AR4Y_SMB_TEST_URI" in
    smb://*) ;;
    *) fail "AR4Y_SMB_TEST_URI must use smb://" ;;
esac
case "$AR4Y_SMB_UNREACHABLE_URI" in
    smb://*) ;;
    *) fail "AR4Y_SMB_UNREACHABLE_URI must use smb://" ;;
esac

URI=${AR4Y_SMB_TEST_URI%/}
UNREACHABLE=${AR4Y_SMB_UNREACHABLE_URI%/}
LIMIT=${AR4Y_SMB_TIMEOUT:-60}

mount_uri() {
    if [ "${AR4Y_SMB_ANONYMOUS:-0}" = 1 ]; then
        timeout "$LIMIT" gio mount --anonymous "$1"
    else
        timeout "$LIMIT" gio mount "$1"
    fi
}

# 1. First connection. On a clean GVfs session this performs the initial mount;
#    with embedded credentials it also checks that no interactive prompt is needed.
if mount_uri "$URI" >/dev/null 2>&1; then
    say "mount: ok"
else
    fail "first mount failed for $URI"
fi

# 2. Reconnection: mounting an already mounted volume must succeed again.
if mount_uri "$URI" >/dev/null 2>&1; then
    say "reconnect: ok"
else
    fail "repeated mount failed for $URI"
fi

# 3. Root listing, including optional standard-folder discovery checks.
LISTING=$(timeout "$LIMIT" gio list "$URI/" 2>/dev/null) || fail "listing $URI/ failed"
if [ -n "${AR4Y_SMB_EXPECT_FOLDERS:-}" ]; then
    for folder in $AR4Y_SMB_EXPECT_FOLDERS; do
        printf '%s\n' "$LISTING" | grep -Fx -- "$folder" >/dev/null 2>&1 \
            || fail "expected folder is missing from listing: $folder"
    done
    say "listing: ok (expected folders found)"
else
    say "listing: ok"
fi

# 4. An unreachable NAS must fail instead of hanging or reporting success.
if mount_uri "$UNREACHABLE" >/dev/null 2>&1; then
    fail "unreachable URI unexpectedly mounted: $UNREACHABLE"
fi
if timeout "$LIMIT" gio list "$UNREACHABLE/" >/dev/null 2>&1; then
    fail "unreachable URI unexpectedly listed: $UNREACHABLE/"
fi
say "unreachable NAS: ok"

# 5. Cleanup. The test share is unmounted unless explicitly kept.
if [ "${AR4Y_SMB_SKIP_UNMOUNT:-0}" != 1 ]; then
    if timeout "$LIMIT" gio mount -u "$URI" >/dev/null 2>&1; then
        say "cleanup: unmounted"
    else
        say "cleanup: warning: could not unmount $URI"
    fi
fi

say "all live checks passed"
