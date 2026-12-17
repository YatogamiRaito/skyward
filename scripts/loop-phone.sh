#!/usr/bin/env bash
# Copyright (c) 2026 The Skyward Authors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Run the recovery's own backup and restore over a phone made of files: its partitions are loop
# devices of this computer, found at /dev/block/by-name as on a phone without A/B slots, in a root
# and a mount namespace of their own. Nothing of this computer's disks is reached by those names.
#
#   ANDROID_NDK_HOME=... scripts/loop-phone.sh [<test name> ...]
#
# Builds the tests for x86_64 Android, linked statically, which an x86_64 Linux runs as it is, and
# runs the ones named on_loop_devices. Needs root for the loop devices (asked for with sudo), Linux
# with loop and ext4, mkfs.ext4, and the x86_64-linux-android target of Rust. SKYWARD_LOOP_ADB, the
# path of an adb, has the tests that a computer takes part in use it.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
if [ -z "${SKYWARD_LOOP_TESTS:-}" ]; then
    tools=${ANDROID_NDK_HOME:?the NDK}/toolchains/llvm/prebuilt/linux-x86_64
    export CC_x86_64_linux_android=$tools/bin/x86_64-linux-android30-clang AR_x86_64_linux_android=$tools/bin/llvm-ar
    export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER=$CC_x86_64_linux_android
    builtins=$(ls "$tools"/lib/clang/*/lib/linux/libclang_rt.builtins-x86_64-android.a | head -1)
    export CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS="-C target-feature=+crt-static -C link-arg=$builtins"
    # The digests of hundreds of megabytes take minutes unoptimized.
    export CARGO_PROFILE_TEST_OPT_LEVEL=2 CARGO_PROFILE_DEV_OPT_LEVEL=2
    SKYWARD_LOOP_TESTS=$(cd "$root" && cargo test --locked --target x86_64-linux-android -p skyward --bin skyward --no-run --message-format=json \
        | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -1)
fi
[ -x "$SKYWARD_LOOP_TESTS" ] || { echo "no tests were built" >&2; exit 1; }
if [ "$(id -u)" != 0 ]; then
    exec sudo SKYWARD_LOOP_TESTS="$SKYWARD_LOOP_TESTS" SKYWARD_LOOP_ADB="${SKYWARD_LOOP_ADB:-}" SKYWARD_LOOP_DATA_MB="${SKYWARD_LOOP_DATA_MB:-}" "$0" "$@"
fi
if [ -z "${SKYWARD_LOOP_INSIDE:-}" ]; then
    SKYWARD_LOOP_INSIDE=1 exec unshare --mount --propagation private "$0" "$@"
fi

work=$(mktemp -d /var/tmp/skyward-loop-phone.XXXXXX)
loops=()
cleanup() {
    for loop in "${loops[@]}"; do losetup -d "$loop" || true; done
    umount -R "$work/root" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

# The phone's root: what the recovery's has, and the tests.
mkdir "$work/root" "$work/images"
mount -t tmpfs none "$work/root"
mkdir -p "$work"/root/{dev,proc,sys,tmp,metadata,cache,skyward/run,etc,backups} "$work/root/data/local/tmp"
mount --rbind /dev "$work/root/dev"
mount --rbind /proc "$work/root/proc"
mount --rbind /sys "$work/root/sys"
# Without this computer's own battery.
if [ -d /sys/class/power_supply ]; then mount -t tmpfs none "$work/root/sys/class/power_supply"; fi
mount -t tmpfs none "$work/root/dev/block"
mkdir "$work/root/dev/block/by-name" "$work/backups"
mount --bind "$work/backups" "$work/root/backups"
cp "$SKYWARD_LOOP_TESTS" "$work/root/tests"
if [ -n "${SKYWARD_LOOP_ADB:-}" ]; then cp "$SKYWARD_LOOP_ADB" "$work/root/adb"; fi

# Its partitions, each a file of its size in KiB. The data partition ends partway through what the
# recovery looks at at once, as a phone's does.
partition() {
    truncate -s "$2K" "$work/images/$1"
    local loop
    loop=$(losetup --find --show "$work/images/$1")
    loops+=("$loop")
    ln -s "$loop" "$work/root/dev/block/by-name/$1"
}
data=$(( ${SKYWARD_LOOP_DATA_MB:-300} * 1024 + 2052 ))
for p in boot:65536 dtbo:8192 vbmeta:64 recovery:81920 super:204800 prism:4096 misc:1024 cache:65536 \
    metadata:16384 "userdata:$data" keydata:1024 keyrefuge:1024 keystore:512 efs:4096 sec_efs:4096; do
    partition "${p%%:*}" "${p##*:}"
done
for p in metadata cache; do mkfs.ext4 -q -F -L "$p" "$work/images/$p"; done
mount "${loops[8]}" "$work/root/metadata"
mkdir -p "$work/root/metadata/vold/metadata_encryption/key"
head -c 72 /dev/urandom >"$work/root/metadata/vold/metadata_encryption/key/encrypted_key"
mount -o remount,ro "$work/root/metadata"
# The phone's table, which names the cache partition for the mark a restore leaves.
mkdir -p "$work/root/vendor/etc"
printf '%s\n' '/dev/block/by-name/cache /cache ext4 noatime,nosuid,nodev wait' >"$work/root/vendor/etc/fstab.qcom"

cd /
env -i PATH=/ TMPDIR=/data/local/tmp SKYWARD_LOOP_PHONE=1 ${SKYWARD_LOOP_ADB:+SKYWARD_LOOP_ADB=/adb} HOME=/tmp \
    "$(command -v chroot)" "$work/root" /tests --ignored --test-threads=1 --nocapture "${@:-on_loop_devices}"
