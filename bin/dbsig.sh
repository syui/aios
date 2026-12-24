#!/bin/sh
# リポジトリの db の署名 (確かめる側は user/src/lib/dbsig.rs と、CI やイメージを作るときのこれ)
#   bin/dbsig.sh sign DB ARCH/KIND KEY > DB.sig    gpg の KEY (指紋) で署名する。bin/aios-db.gpg の鍵のものでなければ、しくじる
#   bin/dbsig.sh verify DB SIG ARCH/KIND           bin/aios-db.gpg の鍵の、ARCH/KIND への署名か
#   bin/dbsig.sh files DIR                         DIR のパッケージが、DIR/aios.db の言うものとちょうど同じか (送る前に。署名は見ない)
#   bin/dbsig.sh tree DIR ARCH                     ai/repo の写し DIR の ARCH を、パッケージの中身まで (取りこんで署名しなおす前に)
set -e
keys=$(cd "$(dirname "$0")" && pwd)/aios-db.gpg
name=aios-db@syui.ai

verify() {
  st=$(gpgv --status-fd 1 --keyring "$keys" "$2" "$1" 2>/dev/null) || { echo "dbsig: $1: the signature is bad, or not by a trusted key" >&2; return 1; }
  what=$(printf '%s\n' "$st" | sed -n "/^\[GNUPG:\] NOTATION_NAME $name\$/,/^\[GNUPG:\] NOTATION_DATA /s/^\[GNUPG:\] NOTATION_DATA //p")
  [ "$what" = "$3" ] || { echo "dbsig: $1: the signature is for \"$what\", not $3" >&2; return 1; }
}

# aios.db のファイル名と sha256 が、置いてあるものと 1 つも違わないか
files() {
  sum=sha256sum
  command -v sha256sum > /dev/null || sum='shasum -a 256'
  tar -xzOf "$1/aios.db" | awk '/^%FILENAME%$/ {getline f} /^%SHA256SUM%$/ {getline s; print s "  " f}' | LC_ALL=C sort > "$tmp/want"
  (cd "$1" && find . -name '*.pkg.tar.zst' | sed 's|^\./||' | tr '\n' '\0' | xargs -0 $sum) | LC_ALL=C sort > "$tmp/have"
  cmp -s "$tmp/want" "$tmp/have" || { echo "dbsig: $1: the packages are not what aios.db says (< aios.db, > here):" >&2; diff "$tmp/want" "$tmp/have" | grep '^[<>]' | head >&2; return 1; }
}

case "$1" in
  sign)
    [ $# = 4 ]
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    gpg --batch --quiet -u "$4!" --digest-algo SHA512 --detach-sign -N "$name=$3" -o "$tmp/sig" "$2"
    verify "$2" "$tmp/sig" "$3"
    cat "$tmp/sig"
    ;;
  verify)
    [ $# = 4 ]
    verify "$2" "$3" "$4"
    ;;
  files)
    [ $# = 2 ]
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    files "$2"
    ;;
  tree)
    [ $# = 3 ]
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    n=0
    for k in rust c desktop lang; do
      d=$2/$3/$k
      [ -d "$d" ] || continue
      n=$((n + 1))
      verify "$d/aios.db" "$d/aios.db.sig" "$3/$k"
      files "$d"
    done
    [ $n -gt 0 ] || { echo "dbsig: no repository in $2/$3" >&2; exit 1; }
    ;;
  *)
    sed -n '2,6s/^# //p' "$0" >&2
    exit 1
    ;;
esac
