#!/bin/bash
# 自分のツール (aios のとなりのリポジトリ) の crate と npm のものを見る・上げる。aish-pkg deps をこのマシンで動かすだけ
#   bin/deps.sh [REPO...] [--update] [--json]
cd "$(dirname "$0")/.." || exit 1
host=$(rustc -vV | sed -n 's/^host: //p')
(cd shell && cargo build -q --release --locked -p aish-pkg --target "$host") || exit 1
if [ "$(uname -s)" != Linux ]; then
  # Linux だけのもの (user など) の C のところは Zig で
  export startdir=$PWD/pkg/rust/aigpt srcdir=$PWD/build/aish-pkg/zig pkgname=deps CARCH=aarch64
  mkdir -p "$srcdir"
  . pkg/rust/cross.sh
  musl_zig || exit 1
  unset AR
fi
exec "shell/target/$host/release/aish-pkg" deps "$@"
