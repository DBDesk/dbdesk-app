#!/usr/bin/env bash
# Build the sidecar for Android — the same binary the phone runs, with the two engines it cannot have.
#
# DuckDB is left out (its C++ engine would add 60-100 MB to the APK) and Oracle is left out (Instant Client has no
# Android build); everything else compiles for aarch64-linux-android as it is.
#
# Needs: rustup target add aarch64-linux-android, and an NDK (27.1.12297006 is what CI uses).
set -euo pipefail

ndk="${ANDROID_NDK_HOME:-$(ls -d "${ANDROID_HOME:-/opt/android-sdk}"/ndk/* 2>/dev/null | head -1)}"
if [ -z "${ndk:-}" ]; then
  echo "no NDK found: set ANDROID_NDK_HOME or ANDROID_HOME" >&2
  exit 1
fi
bin="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
api=24
clang="$bin/aarch64-linux-android${api}-clang"

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$clang"
export CC_aarch64_linux_android="$clang"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CXX_aarch64_linux_android="$bin/aarch64-linux-android${api}-clang++"

cd "$(dirname "$0")/../src-sidecar"
cargo build --release --target aarch64-linux-android --no-default-features "$@"
ls -la target/aarch64-linux-android/release/dbdesk-sidecar
