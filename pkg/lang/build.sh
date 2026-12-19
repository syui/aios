# pkg/lang/*/PKGBUILD が読む。lang_build NAME: ai/lang の tool/NAME を $srcdir/NAME に作る。
#   コンパイラは RATTLE (なければ /opt/lang/bin/rattle)。x86_64 の Linux か aios でだけ動く (Mac では QEMU の aios の中で)。
#   コンパイラも、できたものも、AVX2 のある CPU (x86-64-v3) が要る。ないと Illegal instruction で止まる
#   証明はここでは調べない (--unproved。調べるのは ai/lang で)
lang_build() {
  local lib=$srcdir/lang/rattle/library
  LC_ALL=C "${RATTLE:-/opt/lang/bin/rattle}" build --unproved -O3 --crate-name "$1" --output "$srcdir/$1" \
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
