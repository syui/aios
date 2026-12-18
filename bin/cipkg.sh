#!/bin/sh
# bin/cipkg.sh NAME...: CI (.github/workflows/pkg.yml) が作ったパッケージを GitHub のリリースから取ってきて (SHA256SUMS を
# たしかめる)、repo/$CARCH/KIND/ に置き、CI が版を上げていれば PKGBUILD もリリースのものにする。aish-pkg fetch (pkg_fetch) の
# x86_64 にも使える形: リリースは aarch64 が pkg-NAME、x86_64 (CARCH=x86_64) が pkg-NAME-x86_64。
# あとは CARCH=x86_64 bin/mkrepo.sh と CARCH=x86_64 bin/gitea.sh repo (doc/pkg.md の「x86_64」)
set -e
cd "$(dirname "$0")/.."
[ $# -gt 0 ] || { echo "usage: [CARCH=x86_64] bin/cipkg.sh NAME..." >&2; exit 1; }
arch=${CARCH:-aarch64}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for name; do
  dir=
  for d in pkg/*/"$name"; do
    [ -f "$d/PKGBUILD" ] && dir=$d
  done
  [ -n "$dir" ] || { echo "cipkg: $name: no PKGBUILD in pkg/" >&2; exit 1; }
  kind=$(basename "$(dirname "$dir")")
  tag=pkg-$name
  [ "$arch" = aarch64 ] || tag=$tag-$arch
  url=https://github.com/syui/aios/releases/download/$tag
  rm -rf "${tmp:?}"/*
  curl -fsSL --retry 3 "$url/SHA256SUMS" -o "$tmp/SHA256SUMS" || { echo "cipkg: $name: no release $tag" >&2; exit 1; }
  # SHA256SUMS: "SUM  release/FILE"
  file=$(sed -n "s|^[0-9a-f]\{64\}  release/\([^/]*-$arch\.pkg\.tar\.zst\)\$|\1|p" "$tmp/SHA256SUMS" | head -1)
  case $file in '' | .*) echo "cipkg: $tag: no $arch package in SHA256SUMS" >&2; exit 1 ;; esac
  for f in "$file" PKGBUILD; do
    curl -fsSL --retry 3 "$url/$f" -o "$tmp/$f"
    want=$(awk -v f="release/$f" '$2 == f { print $1 }' "$tmp/SHA256SUMS")
    got=$(sha256sum "$tmp/$f" | cut -d' ' -f1)
    [ -n "$want" ] && [ "$got" = "$want" ] || { echo "cipkg: $tag/$f: sha256 $got (SHA256SUMS says ${want:-nothing})" >&2; exit 1; }
  done
  # NAME-VER-REL-ARCH.pkg.tar.zst の NAME (x86_64 では ffmpeg-static のように PKGBUILD の名前とちがうことがある)
  pkg=${file%-*-*-*.pkg.tar.zst}
  mkdir -p "repo/$arch/$kind"
  rm -f "repo/$arch/$kind/$pkg"-[0-9]*-[0-9]*-"$arch".pkg.tar.zst
  cp "$tmp/$file" "repo/$arch/$kind/$file"
  # PKGBUILD は、CI が版を上げたとき (パッケージの版が手元の PKGBUILD の版とちがうとき) だけリリースのものに。同じ版なら
  # 手元のものをのこす (リリースのあとで、その CPU の中身を変えない直し (ほかの CPU のことなど) をしていることがある)
  ver=${file#"$pkg"-}
  ver=${ver%-"$arch".pkg.tar.zst}
  have=$(cd "$dir" && CARCH=$arch bash -c '. ./PKGBUILD > /dev/null 2>&1; printf %s "${epoch:+$epoch:}$pkgver-$pkgrel"')
  more=
  if [ "$ver" != "$have" ] && ! cmp -s "$tmp/PKGBUILD" "$dir/PKGBUILD"; then
    cp "$tmp/PKGBUILD" "$dir/PKGBUILD"
    more=" (PKGBUILD updated: $have → $ver)"
  fi
  echo "$tag → repo/$arch/$kind/$file$more"
done
