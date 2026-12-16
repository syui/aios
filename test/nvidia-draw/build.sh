#!/bin/sh
# 画面なしの Vulkan のテスト (draw.c) を建てる: build.sh OUT (cc と glslangValidator と Vulkan のヘッダが要る。CC と CFLAGS で決められる)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for s in fill.comp tri.vert tri.frag; do
  glslangValidator -V --vn "$(echo $s | tr . _)" "$here/$s" -o "$tmp/$s.h" > "$tmp/log" || { cat "$tmp/log"; exit 1; }
done
${CC:-cc} -O2 -Wall ${CFLAGS:-} -I"$tmp" "$here/draw.c" -o "$1" -ldl
