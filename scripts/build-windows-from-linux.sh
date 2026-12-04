#!/usr/bin/env bash
# Cross-compiles Ferry.exe and ferry-cli.exe for 64-bit Windows from Linux using MinGW.
#
# On Windows you don't need this: just run `cargo build --release`.
#
# Needs: gcc-mingw-w64-x86-64 (for the linker and windres) and the Rust standard library for
# x86_64-pc-windows-gnu, either from `rustup target add x86_64-pc-windows-gnu` or, when rustup
# can't download it, built from source with BUILD_STD=1 (needs the rust-src component).
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=x86_64-pc-windows-gnu
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
export WINDRES=x86_64-w64-mingw32-windres
# Link the MinGW runtime statically so the exe needs no extra DLLs.
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C target-feature=+crt-static"

if [[ "${BUILD_STD:-0}" == "1" ]]; then
  RUSTC_BOOTSTRAP=1 cargo build --release --target "$TARGET" -Zbuild-std=std,panic_unwind --bins
else
  cargo build --release --target "$TARGET" --bins
fi

mkdir -p dist
cp "target/$TARGET/release/ferry.exe" dist/Ferry.exe
cp "target/$TARGET/release/ferry-cli.exe" dist/ferry-cli.exe
ls -la dist
