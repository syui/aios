# pkg/lang/*/PKGBUILD が読む。lang_build NAME: ai/lang の tool/NAME を $srcdir/NAME に作る。
#   コンパイラは AILANG (なければパッケージ ailang の /opt/lang/bin/ailang)。x86_64 の Linux か aios でだけ動く
#   コンパイラも、できたものも、AVX2 のある CPU (x86-64-v3) が要る。ないと Illegal instruction で止まる
#   証明はここでは調べない (--unproved。調べるのは ai/lang で)
#   自分たちのライブラリ (ai/lang の lib/) は、クレートの uses に 1 行 1 つ書いたもの (ai/lang の tool/prove.sh と同じ読み方)
lang_build() {
  local name lib=$srcdir/lang/rattle/library own=$srcdir/lang/lib tool=$srcdir/lang/tool/$1 words=()
  for name in $(lang_uses "$tool"); do
    words+=("$name=$own/$name/src/lib.rt,core,std$(lang_uses "$own/$name" | sed 's/^/,/' | tr -d '\n')")
  done
  LC_ALL=C "${AILANG:-/opt/lang/bin/ailang}" build --unproved -O3 --crate-name "$1" --output "$srcdir/$1" \
    --library-crates core,os,access,heap,global,alloc,std \
    "core=$lib/core/src/lib.rt" \
    "os=$lib/os/src/lib.rt,core" \
    "access=$lib/access/src/lib.rt,core,os" \
    "heap=$lib/heap/src/lib.rt,core,access,os" \
    "global=$lib/global/src/lib.rt,core" \
    "alloc=$lib/alloc/src/lib.rt,core,global" \
    "std=$lib/std/src/lib.rt,core,access,alloc,global,heap,os" \
    "${words[@]}" \
    "$1=$tool/src/main.rt,core,std$(lang_uses "$tool" | sed 's/^/,/' | tr -d '\n')"
}

# lang_uses FOLDER: FOLDER のクレートが使う lib/ のもの。下のものから
lang_uses() {
  local name
  [ ! -f "$1/uses" ] || while read -r name; do lang_uses "$srcdir/lang/lib/$name"; echo "$name"; done < "$1/uses" | awk '!seen[$0]++'
}

# lang_notices NAME: 中に入る標準ライブラリ (Apache-2.0 と、その元になったもの) の文を /usr/share/licenses/NAME に
lang_notices() {
  local f to=$pkgdir/usr/share/licenses/$1
  install -Dm644 "$srcdir/lang/NOTICE" "$to/NOTICE"
  (cd "$srcdir/lang" && find rattle/LICENSE rattle/NOTICE rattle/library -type f \
    \( -name 'LICENSE*' -o -name 'UNLICENSE*' -o -name 'NOTICE*' -o -name 'COPYING*' -o -name 'COPYRIGHT*' -o -name 'AUTHORS*' \)) |
    while read -r f; do install -Dm644 "$srcdir/lang/$f" "$to/$f"; done
}
