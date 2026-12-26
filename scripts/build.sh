#!/bin/bash
# Cross-builds rewind.exe for Windows. Needs the x86_64-pc-windows-gnu Rust target and llvm-mingw on PATH.
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-clang}"
export AR_x86_64_pc_windows_gnu="${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}"
# Keep the builder's home folder out of the exe.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo --remap-path-prefix=$PWD=."
cargo "${1:-build}" --release --target x86_64-pc-windows-gnu "${@:2}"
