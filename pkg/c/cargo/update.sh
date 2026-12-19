#!/bin/sh
# cargo.install の版を PKGBUILD の pkgver にして、部品の sha256 を static.rust-lang.org のものに書きかえる。
# 版を上げたあと (pkg_edit cargo) に動かす: sh pkg/c/cargo/update.sh
set -e
cd "$(dirname "$0")"
v=$(sed -n 's/^pkgver=//p' PKGBUILD)
sed "s/^_v=.*/_v=$v/" cargo.install > cargo.install.new
m=
while IFS= read -r l; do
  case $l in
    'x86_64)') m=x86_64 ;;
    '*)') m=aarch64 ;;
    *'-$_v'*:*)
      n=${l%:*}
      n=${n#*_parts=?}
      n=$(printf '%s' "$n" | sed "s/\$_v/$v/; s/\$_t/$m-unknown-linux-musl/")
      sum=$(curl -fsS "https://static.rust-lang.org/dist/$n.tar.gz.sha256" | cut -d' ' -f1)
      [ ${#sum} = 64 ] || { echo "update.sh: $n: no sha256" >&2; exit 1; }
      echo "$n $sum" >&2
      case $l in *'"') q='"' ;; *) q= ;; esac
      l=${l%:*}:$sum$q
      ;;
  esac
  printf '%s\n' "$l"
done < cargo.install.new > cargo.install.sums
cat cargo.install.sums > cargo.install
rm -f cargo.install.new cargo.install.sums
