# pkg/lang/*/PKGBUILD が読む。ツールのパッケージは、証明の判定が作った実行ファイルを包む (aisum と aihex の PKGBUILD)。
#   コンパイラも、できたものも、AVX2 のある CPU (x86-64-v3) が要る。ないと Illegal instruction で止まる

# lang_notices NAME: 中に入る標準ライブラリ (Apache-2.0 と、その元になったもの) の文を /usr/share/licenses/NAME に
lang_notices() {
  local f to=$pkgdir/usr/share/licenses/$1
  install -Dm644 "$srcdir/lang/NOTICE" "$to/NOTICE"
  (cd "$srcdir/lang" && find rattle/LICENSE rattle/NOTICE rattle/library -type f \
    \( -name 'LICENSE*' -o -name 'UNLICENSE*' -o -name 'NOTICE*' -o -name 'COPYING*' -o -name 'COPYRIGHT*' -o -name 'AUTHORS*' \)) |
    while read -r f; do install -Dm644 "$srcdir/lang/$f" "$to/$f"; done
}
