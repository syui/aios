#!/bin/sh
# bin/fetchpkg.sh KIND NAME...: ai/repo のパッケージを repo/$CARCH/KIND/ に取ってくる (sha256 を aios.db でたしかめる)。
#   CARCH は aarch64 (既定) か x86_64。x86_64 で NAME がなければ NAME-static (zlib → zlib-static。doc/pkg.md の「x86_64」)。
#   NAME が --all なら、その KIND のものをみな (CARCH=x86_64 bin/gitea.sh repo は x86_64/KIND を手元のもので置きかえるので、
#   送る前に、手元にないものをそろえる)
set -e
cd "$(dirname "$0")/.."
[ $# -ge 2 ] || { echo "usage: [CARCH=x86_64] bin/fetchpkg.sh KIND NAME... | --all" >&2; exit 1; }
kind=$1
shift
arch=${CARCH:-aarch64}
top=https://git.syui.ai/ai/repo/raw/branch/main/$arch
repo=repo/$arch/$kind
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --retry 3 "$top/$kind/aios.db" -o "$tmp/aios.db"
curl -fsSL --retry 3 "$top/$kind/aios.db.sig" -o "$tmp/aios.db.sig"
bin/dbsig.sh verify "$tmp/aios.db" "$tmp/aios.db.sig" "$arch/$kind"
mkdir "$tmp/db"
tar -xzf "$tmp/aios.db" -C "$tmp/db"
mkdir -p "$repo"
field() { sed -n "/^%$1%\$/{n;p;}" "$2"; }
if [ "$1" = --all ]; then
  set -- $(for x in "$tmp/db"/*/desc; do field NAME "$x"; done)
fi
for name in "$@"; do
  d=
  for want in "$name" "$name-static"; do
    for x in "$tmp/db/$want"-[0-9]*; do
      [ -f "$x/desc" ] || continue
      [ "$(field NAME "$x/desc")" = "$want" ] && d=$x
    done
    [ -n "$d" ] && break
    [ "$arch" = x86_64 ] || break
  done
  [ -n "$d" ] || { echo "fetchpkg: $name is not in ai/repo ($arch/$kind)" >&2; exit 1; }
  file=$(field FILENAME "$d/desc")
  case $file in '' | */* | .*) echo "fetchpkg: $name: bad file name in aios.db: $file" >&2; exit 1 ;; esac
  sum=$(field SHA256SUM "$d/desc")
  if [ ! -f "$repo/$file" ]; then
    echo "fetchpkg: $file"
    curl -fsSL --retry 3 "$top/$kind/$file" -o "$repo/$file.part"
    mv "$repo/$file.part" "$repo/$file"
  fi
  if [ -n "$sum" ] && [ "$(sha256sum "$repo/$file" | cut -d' ' -f1)" != "$sum" ]; then
    echo "fetchpkg: $file: checksum mismatch" >&2
    rm -f "$repo/$file"
    exit 1
  fi
done
