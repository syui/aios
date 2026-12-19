# pkg/lang/*/PKGBUILD が読む。lang_build NAME: ai/lang の tool/NAME を $srcdir/NAME に作る。
#   コンパイラは AILANG (なければパッケージ ailang の /opt/lang/bin/ailang)。x86_64 の Linux か aios でだけ動く
#   コンパイラも、できたものも、AVX2 のある CPU (x86-64-v3) が要る。ないと Illegal instruction で止まる
#   証明はここでは調べない (--unproved。調べるのは ai/lang で)
lang_build() {
  local lib=$srcdir/lang/rattle/library
  LC_ALL=C "${AILANG:-/opt/lang/bin/ailang}" build --unproved -O3 --crate-name "$1" --output "$srcdir/$1" \
    --library-crates core,os,access,heap,global,alloc,std \
    "core=$lib/core/src/lib.rt" \
    "os=$lib/os/src/lib.rt,core" \
    "access=$lib/access/src/lib.rt,core,os" \
    "heap=$lib/heap/src/lib.rt,core,access,os" \
    "global=$lib/global/src/lib.rt,core" \
    "alloc=$lib/alloc/src/lib.rt,core,global" \
    "std=$lib/std/src/lib.rt,core,access,alloc,global,heap,os" \
    "$1=$srcdir/lang/tool/$1/src/main.rt,core,std"
}

# lang_notices NAME: 中に入る標準ライブラリ (Apache-2.0 と、その元になったもの) の文を /usr/share/licenses/NAME に
lang_notices() {
  local f to=$pkgdir/usr/share/licenses/$1
  install -Dm644 "$srcdir/lang/NOTICE" "$to/NOTICE"
  (cd "$srcdir/lang" && find rattle/LICENSE rattle/NOTICE rattle/library -type f \
    \( -name 'LICENSE*' -o -name 'UNLICENSE*' -o -name 'NOTICE*' -o -name 'COPYING*' -o -name 'COPYRIGHT*' -o -name 'AUTHORS*' \)) |
    while read -r f; do install -Dm644 "$srcdir/lang/$f" "$to/$f"; done
}
