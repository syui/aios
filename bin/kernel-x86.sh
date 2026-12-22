#!/bin/sh
set -e
cd "$(dirname "$0")/../kernel"
export RUSTC_BOOTSTRAP=1
export CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS="-Zretpoline-external-thunk -Zfunction-return=thunk-extern $CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS"
exec cargo build --release --locked --target x86_64-unknown-none -Zbuild-std=core,alloc,compiler_builtins -Zbuild-std-features=compiler-builtins-mem "$@"
