#!/bin/bash
set -e
root=$(cd "$(dirname "$0")/.." && pwd)
CARCH=${CARCH:-aarch64}
PKGDEST=${PKGDEST:-}
if [ -z "$PACKAGER" ]; then
  name=$(git -C "$root" config user.name 2>/dev/null)
  mail=$(git -C "$root" config user.email 2>/dev/null)
  PACKAGER=${name:+$name${mail:+ <$mail>}}
  PACKAGER=${PACKAGER:-Unknown Packager}
fi
export CARCH PACKAGER

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

fetch_git() {
  local dir=$1 url=$2 frag=$3 ref
  case $frag in
    tag=*) ref=refs/tags/${frag#tag=} ;;
    commit=*) ref=${frag#commit=} ;;
    branch=*) ref=refs/heads/${frag#branch=} ;;
    '') ref=HEAD ;;
    *) echo "mkpkg: unknown fragment #$frag" >&2; return 1 ;;
  esac
  case $ref in
    HEAD|refs/heads/*)
      [ -f "$dir/.git/shallow" ] && rm -rf "$dir"
      [ -d "$dir/.git" ] || git init -q "$dir"
      git -C "$dir" fetch -q --filter=blob:none "$url" "$ref" ;;
    *)
      [ -d "$dir/.git" ] || git init -q "$dir"
      git -C "$dir" fetch -q --depth 1 "$url" "$ref" ;;
  esac
  git -C "$dir" checkout -q --force FETCH_HEAD
}

rust_paths() {
  local home=${CARGO_HOME:-$HOME/.cargo} root_rs flags d t
  command -v rustc >/dev/null || return 0
  case $HOME$root$srcdir in *[[:space:]]*) return 0 ;; esac
  root_rs=$(rustc --print sysroot)/lib/rustlib/src/rust
  flags="--remap-path-prefix=$HOME=/home --remap-path-prefix=$root=/usr/src/aios --remap-path-prefix=$srcdir=/usr/src/$pkgname"
  for d in "$home"/registry/src/*; do
    [ -d "$d" ] && flags="$flags --remap-path-prefix=$d=/usr/src/cargo"
  done
  flags="$flags --remap-path-prefix=$root_rs=/rustc/$(rustc -vV | sed -n 's/^commit-hash: //p')"
  for t in LINUX_MUSL LINUX_GNU NONE NONE_SOFTFLOAT UEFI; do
    export "CARGO_TARGET_AARCH64_UNKNOWN_${t}_RUSTFLAGS=$flags" "CARGO_TARGET_X86_64_UNKNOWN_${t}_RUSTFLAGS=$flags"
  done
}

no_paths() {
  local found
  case $HOME in '' | / | /root | /home/ai | /home/runner) return 0 ;; esac
  found=$(cd "$pkgdir" && LC_ALL=C grep -rlaF -e "$HOME/" . | sort -u)
  [ -z "$found" ] && return 0
  echo "mkpkg: $pkgname: the build machine's paths ($HOME) are in:" >&2
  printf '%s\n' "$found" | sed 's/^/  /' >&2
  return 1
}

# 作った記録 (.PKGINFO の xdata。pacman の key=value の書き足し。aish-pkg info が読む):
#   aios=COMMIT      作ったときの aios の commit。パッケージのディレクトリか、作るのに使う pkg/*/*.sh と mkpkg.sh を
#                    書きかえたまま (commit 前) なら COMMIT+dirty。PKGBUILD はのぞく (中身は次の blob で決まる。pkg_rebuild や
#                    pkg_update は PKGBUILD を書きかえてから作り、あとで commit するので、みな dirty になってしまう)
#   pkgbuild=BLOB    PKGBUILD の git の blob (git log --find-object=BLOB で、それを入れた commit がわかる。dirty でも)
#   built=WHERE      local か、GitHub Actions の run の URL
#   source=SRC sha256=HEX / source=git+URL#FRAG commit=HEX   使った source (patch など横のファイルも) の中身
made_by() {
  local c
  if c=$(git -C "$root" rev-parse HEAD 2>/dev/null); then
    [ -n "$(git -C "$root" status --porcelain -- "$startdir" ":(exclude)$startdir/PKGBUILD" "$root"/pkg/*/*.sh "$root/bin/mkpkg.sh" 2>/dev/null)" ] && c=$c+dirty
    xdata+=("aios=$c")
    c=$(git -C "$root" hash-object "$startdir/PKGBUILD" 2>/dev/null) && xdata+=("pkgbuild=$c")
  fi
  if [ -n "$GITHUB_RUN_ID" ] && [ -n "$GITHUB_REPOSITORY" ]; then
    xdata+=("built=${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID")
  else
    xdata+=("built=local")
  fi
  xdata+=("${srcs[@]}")
}

pkginfo() {
  local k=$1 v
  shift
  for v in "$@"; do
    [ -n "$v" ] && printf '%s = %s\n' "$k" "$v"
  done
  return 0
}

make_one() (
  startdir=$(cd "$1" && pwd)
  dest=$PKGDEST
  if [ -z "$dest" ]; then
    kind=$(basename "$(dirname "$startdir")")
    dest=$root/repo/$CARCH/$kind
  fi
  mkdir -p "$dest"
  cd "$startdir"
  source ./PKGBUILD
  case " ${arch[*]} " in
    *" any "* | *" $CARCH "*) ;;
    *) echo "mkpkg: $pkgname is for ${arch[*]}, not $CARCH" >&2; exit 1 ;;
  esac
  # 作る場所は CPU ごとに (aarch64 はいままでどおり build/makepkg/NAME、ほかは build/makepkg/CARCH/NAME)。
  # 同じ場所だと、前に別の CPU で作ったものが残る (vim の configure は config.cache の CC がちがうと止まる)
  work=$root/build/makepkg/$pkgname
  [ "$CARCH" = aarch64 ] || work=$root/build/makepkg/$CARCH/$pkgname
  srcdir=$work/src
  pkgdir=$work/pkg
  export startdir srcdir pkgdir
  mkdir -p "$srcdir"
  rm -f "$srcdir/.c_deps" "$srcdir/.toolchain"

  i=0
  srcs=()
  for s in "${source[@]}"; do
    want=${sha256sums[$i]:-SKIP}
    i=$((i + 1))
    name=
    src=$s
    case $s in *::*) name=${s%%::*}; src=${s#*::} ;; esac
    case $src in
      git+*)
        u=${src#git+}
        frag=
        case $u in *'#'*) frag=${u#*#}; u=${u%%#*} ;; esac
        [ -n "$name" ] || { name=${u##*/}; name=${name%.git}; }
        echo "==> $pkgname: $u ${frag}"
        fetch_git "$srcdir/$name" "$u" "$frag"
        srcs+=("source=$src commit=$(git -C "$srcdir/$name" rev-parse HEAD)")
        ;;
      *://*)
        [ -n "$name" ] || name=${src##*/}
        if [ ! -f "$srcdir/$name" ]; then
          curl -fsSL --retry 4 --retry-all-errors --retry-delay 3 -o "$srcdir/$name.part" "$src" || {
            case $src in https://ftp.gnu.org/gnu/*) ;; *) exit 1 ;; esac
            echo "==> $pkgname: ftp.gnu.org failed, trying ftpmirror.gnu.org" >&2
            curl -fsSL --retry 4 --retry-all-errors --retry-delay 3 -o "$srcdir/$name.part" "https://ftpmirror.gnu.org/${src#https://ftp.gnu.org/gnu/}"
          }
          mv "$srcdir/$name.part" "$srcdir/$name"
        fi
        got=$(sha256 "$srcdir/$name")
        if [ "$want" != SKIP ] && [ "$got" != "$want" ]; then
          echo "mkpkg: $name: sha256 mismatch" >&2
          rm -f "$srcdir/$name"
          exit 1
        fi
        srcs+=("source=$src sha256=$got")
        ;;
      *)
        [ -n "$name" ] || name=$src
        ln -sfn "$startdir/$src" "$srcdir/$name"
        srcs+=("source=$src sha256=$(sha256 "$startdir/$src")")
        ;;
    esac
  done

  if declare -F pkgver >/dev/null; then
    pkgver=$(cd "$srcdir" && pkgver)
  fi
  rust_paths
  for f in prepare build; do
    if declare -F $f >/dev/null; then
      echo "==> $pkgname: $f()"
      (cd "$srcdir" && $f)
    fi
  done
  echo "==> $pkgname: package()"
  rm -rf "$pkgdir"
  mkdir -p "$pkgdir"
  (cd "$srcdir" && umask 022 && package)
  no_paths
  if [ -n "$install" ]; then
    cp "$startdir/$install" "$pkgdir/.INSTALL"
    chmod 644 "$pkgdir/.INSTALL"
  fi

  fullver=$pkgver-$pkgrel
  [ -n "$epoch" ] && [ "$epoch" != 0 ] && fullver=$epoch:$fullver
  pkgarch=$CARCH
  [ "${arch[*]}" = any ] && pkgarch=any
  size=$(du -sb --apparent-size "$pkgdir" | cut -f1)
  cdeps=()
  for f in "$srcdir/.c_deps" "$srcdir/.toolchain"; do
    if [ -f "$f" ]; then
      mapfile -t -O "${#cdeps[@]}" cdeps < "$f"
    fi
  done
  xdata=()
  made_by
  {
    echo "# Generated by aios bin/mkpkg.sh"
    pkginfo pkgname "$pkgname"
    pkginfo pkgbase "${pkgbase:-$pkgname}"
    pkginfo pkgver "$fullver"
    pkginfo pkgdesc "$pkgdesc"
    pkginfo url "$url"
    pkginfo builddate "$(date +%s)"
    pkginfo packager "$PACKAGER"
    pkginfo size "$size"
    pkginfo arch "$pkgarch"
    pkginfo license "${license[@]}"
    pkginfo replaces "${replaces[@]}"
    pkginfo conflict "${conflicts[@]}"
    pkginfo provides "${provides[@]}"
    pkginfo backup "${backup[@]}"
    pkginfo depend "${depends[@]}"
    pkginfo optdepend "${optdepends[@]}"
    pkginfo makedepend "${cdeps[@]}"
    pkginfo xdata "${xdata[@]}"
  } > "$pkgdir/.PKGINFO"

  rm -f "$dest/$pkgname"-[0-9]*-[0-9]*-{any,"$CARCH"}.pkg.tar.zst
  out=$dest/$pkgname-$fullver-$pkgarch.pkg.tar.zst
  cd "$pkgdir"
  mapfile -t top < <(LC_ALL=C ls -A | grep -vx '.PKGINFO')
  tar --numeric-owner --owner=0 --group=0 -cf - .PKGINFO "${top[@]}" | zstd -q -T0 -19 -f -o "$out"
  echo "==> made ${out#"$root"/}"
)

[ $# -gt 0 ] || { echo "usage: $0 pkg/rust/NAME | pkg/c/NAME ..." >&2; exit 1; }
for d in "$@"; do
  make_one "$d"
done
