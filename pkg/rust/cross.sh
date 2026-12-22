# PKGBUILD の build() から . で読む: aios ($CARCH: aarch64 か x86_64) 向けに Rust のツールを
# musl の静的バイナリとしてクロスビルドする設定
#   必要なもの: rustup (target $CARCH-unknown-linux-musl) と、C の依存のためのコンパイラ (aarch64 は
#   aarch64-linux-gnu-gcc、x86_64 は CC_x86_64_unknown_linux_musl か musl-gcc。なければ Zig: musl_zig)

TARGET=${CARCH:=aarch64}-unknown-linux-musl
export CC_aarch64_unknown_linux_musl=aarch64-linux-gnu-gcc
export AR_aarch64_unknown_linux_musl=aarch64-linux-gnu-ar
# C の部分は glibc 用のクロスコンパイラで作るので、musl にない __*_chk を呼ばないよう FORTIFY を切る
export CFLAGS_aarch64_unknown_linux_musl="-U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=0"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
# デバッグ情報は持たない (rootfs はカーネルに埋め込まれる)
export CARGO_PROFILE_RELEASE_DEBUG=false
export CARGO_PROFILE_RELEASE_STRIP=symbols
# makepkg の CFLAGS/LDFLAGS (x86_64 用) を cargo や cc に渡さない
unset CFLAGS CXXFLAGS LDFLAGS RUSTFLAGS

# musl_build [cargo の引数...]: 今のディレクトリの crate をビルドする
# (rust-toolchain.toml で版が決まっていても、その版に target を入れる)
musl_build() {
  if [ "$CARCH" = x86_64 ] && [ -z "$CC_x86_64_unknown_linux_musl" ]; then
    if command -v musl-gcc >/dev/null; then export CC_x86_64_unknown_linux_musl=musl-gcc; else musl_zig || return 1; fi
  elif [ "$CARCH" = aarch64 ] && ! command -v "$CC_aarch64_unknown_linux_musl" >/dev/null; then
    musl_zig || return 1
  fi
  rustup target add "$TARGET" >/dev/null 2>&1 || true
  cargo build --release --locked --target "$TARGET" "$@"
}

# cargo_update CRATE@VER...: 配布元の Cargo.lock の CRATE が、同じ semver の中で VER より古ければ VER にする
# (cargo update --precise)。直った版が出ているのに配布元がまだ上げていないもの (cargo audit の RUSTSEC や yanked) に。
# 番号を PKGBUILD に書いておくと aish の vulns も直したと見る。配布元が上げていれば何もしない (なくなれば、そう言う)。
# musl_build の前に、Cargo.lock のあるところで呼ぶ
cargo_update() {
  local a c want v found
  for a; do
    c=${a%@*} want=${a#*@} found=
    for v in $(awk -v n="\"$c\"" '$1 == "name" && $3 == n { getline; gsub(/"/, "", $3); print $3 }' Cargo.lock); do
      [ "$(semver_series "$v")" = "$(semver_series "$want")" ] || continue
      found=1
      [ "$(printf '%s\n' "$want" "$v" | sort -V | head -1)" = "$want" ] && continue
      cargo update -p "$c@$v" --precise "$want" || return 1
    done
    [ -n "$found" ] || echo "cargo_update: no $c $(semver_series "$want").* in Cargo.lock (upstream moved on: drop $a)" >&2
  done
}

# crate_licenses [cargo tree の引数 (--features など)]: 中に入る crate の名前、版、license と、その文を $srcdir/crates.txt に
# まとめる (MIT も Apache-2.0 も、配るバイナリに文をつけるのが決まり)。package() で /usr/share/licenses/$pkgname/ に入れる。
# MIT かほかかを選べるものは MIT の文だけ。同じ文は 1 つに。ビルドのときだけのもの (proc-macro) は入れない。
# 自分のもの (ai/kit) は入れない。文を持たない crate は、一覧に license の名前と場所だけ書く。musl_build のあとで、Cargo.lock のあるところで呼ぶ
crate_licenses() {
  local home=${CARGO_HOME:-$HOME/.cargo} tmp=$srcdir/crates out=$srcdir/crates.txt p l name ver dir f files sum
  rm -rf "$tmp"
  mkdir -p "$tmp"
  cargo tree --locked --target "$TARGET" -e normal,no-proc-macro --prefix none --no-dedupe -f '{p}|{l}' "$@" > "$tmp/tree" || return 1
  sed 's/ (\*)$//' "$tmp/tree" | grep -v -e ' (/' -e ' (https://git.syui.ai/ai/' | LC_ALL=C sort -u > "$tmp/crates"
  [ -s "$tmp/crates" ] || { echo "crate_licenses: no crates" >&2; return 1; }
  {
    echo "$pkgname contains these crates (https://crates.io/crates/NAME/VERSION). Their license texts follow."
    echo
  } > "$out"
  while IFS='|' read -r p l; do
    name=${p%% *} ver=${p#* v} ver=${ver%% *}
    dir=
    for f in "$home"/registry/src/*/"$name-$ver"; do [ -d "$f" ] && dir=$f; done
    [ -n "$dir" ] || { echo "crate_licenses: no source of $name $ver" >&2; return 1; }
    files=$(find "$dir" -maxdepth 1 -type f \( -iname 'license*' -o -iname 'licence*' -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' -o -iname 'unlicense*' \) | LC_ALL=C sort)
    case $l in
      *AND*) ;;
      *MIT*) f=$(printf '%s\n' "$files" | grep -i -E '/[^/]*mit[^/]*$|/(notice|copyright)[^/]*$' || true)
        printf '%s\n' "$f" | grep -q -i -E '/[^/]*mit[^/]*$' && files=$f ;;
    esac
    if [ -z "$files" ]; then
      echo "$name $ver: $l (no license file in the crate)" >> "$out"
      continue
    fi
    echo "$name $ver: $l" >> "$out"
    while read -r f; do
      sum=$(tr -d '\r' < "$f" | cksum | tr ' ' -)
      [ -f "$tmp/$sum.text" ] || tr -d '\r' < "$f" > "$tmp/$sum.text"
      echo "$name $ver" >> "$tmp/$sum.who"
    done <<< "$files"
  done < "$tmp/crates"
  for f in "$tmp"/*.text; do
    {
      printf '\n%s\n' "--------------------------------------------------------------------------------"
      paste -s -d, "${f%.text}.who" | sed 's/,/, /g'
      echo
      cat "$f"
    } >> "$out"
  done
}

# 同じ semver の版の名前: 1.0.103 → 1、0.9.20 → 0.9
semver_series() {
  case $1 in 0.*) echo "${1%.*}" ;; *) echo "${1%%.*}" ;; esac
}

# musl_zig: C の依存を Zig (musl のヘッダー) で作る。glibc のクロスコンパイラは glibc 2.38 からの
# __isoc23_strtol などを呼ぶ形にしてしまい、musl とつながらないことがある (aws-lc など)。
# Zig は pkg/c/zig.sh と同じもの (build/zig/)。musl_build の前に呼ぶ
musl_zig() {
  . "$startdir/../../c/zig.sh"
  zig_env || return 1
  unset CC CXX AR RANLIB CFLAGS CXXFLAGS LDFLAGS
  # cc-rs が付ける --target=$CARCH-unknown-linux-musl (Rust の名前) は Zig に通じないので外す。
  # Zig は -O のないものに UBSan を入れる (__ubsan_handle_* は Rust のリンクにはない) ので切る。
  # -march=armv8-a (llama.cpp の ggml が付ける) は Zig に通じないので、同じ意味の -mcpu=generic に
  for t in cc c++; do
    cat > "$srcdir/zig-$t" <<ZIG
#!/bin/sh
for a; do
  shift
  case \$a in --target=*) ;; -march=armv8-a) set -- "\$@" -mcpu=generic ;; *) set -- "\$@" "\$a" ;; esac
done
exec zig $t -target $ZIG_TARGET -fno-sanitize=undefined "\$@"
ZIG
    chmod +x "$srcdir/zig-$t"
  done
  printf '#!/bin/sh\nexec zig ar "$@"\n' > "$srcdir/zig-ar"
  chmod +x "$srcdir/zig-ar"
  export "CC_${CARCH}_unknown_linux_musl=$srcdir/zig-cc" "CXX_${CARCH}_unknown_linux_musl=$srcdir/zig-c++" "AR_${CARCH}_unknown_linux_musl=$srcdir/zig-ar"
  unset "CFLAGS_${CARCH}_unknown_linux_musl"
  # configure を動かすもの (jemalloc) は AR だけを見る。Mac の ar は ELF の名前の表を作らない
  [ "$(uname -s)" != Darwin ] || export AR=$srcdir/zig-ar
}
