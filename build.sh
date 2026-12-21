#!/usr/bin/env bash
set -Eeuo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

# lib/packaging.sh strips the Rust cdylib with "$NDK_TOOLCHAIN/llvm-strip" and, when that is
# unset, warns and ships the unstripped .so - a 139 MB APK instead of roughly 86 MB. Nothing in
# the SDK bootstrap exports NDK_TOOLCHAIN, so derive it from whichever NDK root is present.
if [[ -z "${NDK_TOOLCHAIN:-}" ]]; then
    for root in "${NDK_HOME:-}" "${ANDROID_NDK_HOME:-}" "${ANDROID_NDK_ROOT:-}" "${ANDROID_NDK:-}"; do
        [[ -n "$root" && -d "$root" ]] || continue
        found="$( { find "$root" -maxdepth 6 -type f -name llvm-strip 2>/dev/null | head -n 1; } || true )"
        if [[ -n "$found" ]]; then
            export NDK_TOOLCHAIN="$(dirname "$found")"
            break
        fi
    done
fi
echo "strip toolchain: ${NDK_TOOLCHAIN:-<none found>}"
exec bash "$ROOT/lib/build-common.sh" release "$@"
