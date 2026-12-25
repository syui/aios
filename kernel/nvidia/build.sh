#!/bin/sh
# NVIDIA のオープンなカーネルモジュールの、OS によらない 2 つの部品 (RM と画面の NVKMS) を clang で建て、つなぎ (os.c、
# kms.c、drm.c、none.c、fmt.c) とあわせて 1 つの .o にする。カーネル (x86_64 だけ) に入れるには、その場所を AIOS_NVIDIA で:
#   kernel/nvidia/build.sh && AIOS_NVIDIA=$PWD/build/nvidia/nvidia.o bin/kernel-x86.sh
# 出すものは build/nvidia/ (か引数の場所) に。NVIDIA のソース (MIT か GPL-2) は、ここに置かずに版をコミットで決めて取ってくる。
# 要るもの: git、make、clang と、rustup の llvm-tools (か、LLVM の ld.lld、llvm-ar、llvm-nm、llvm-objcopy)。Mac でも
set -eu
VERSION=620.85.02
COMMIT=f6913565e860631c94879f463d0f3e0a7e7da9e2
URL=${AIOS_NVIDIA_URL:-https://github.com/NVIDIA/open-gpu-kernel-modules}

here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$here/../../build/nvidia}
mkdir -p "$out/bin"
out=$(cd "$out" && pwd)
src=$out/src
jobs=$(getconf _NPROCESSORS_ONLN)

# 道具: make には、ここに置く小さな入れものの名前で渡す (NVIDIA の Makefile は CC などに空白のあるものを受けない)
rust=$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin
tool() {
  for t in "$rust/$1" "$(command -v "$1" || true)" "$(command -v "${2:-$1}" || true)"; do
    [ -x "$t" ] && { echo "$t"; return; }
  done
  echo "build.sh: $1 がない (rustup component add llvm-tools か、LLVM のパッケージ)" >&2
  return 1
}
wrap() { printf '#!/bin/sh\nexec %s "$@"\n' "$2" > "$out/bin/$1" && chmod +x "$out/bin/$1"; }
clang=${CLANG:-clang}
# clang-20 なら clang++-20
clangxx=$(echo "$clang" | sed 's/\(-[0-9]*\)\{0,1\}$/++\1/')
# 間接の分岐と ret は、カーネルの手当て (arch/x86_64/cpuvuln.rs の thunk) を通す
target="--target=x86_64-unknown-linux-gnu -mretpoline-external-thunk -mfunction-return=thunk-extern"
wrap cc "$clang $target"
# clang は、C++ の仮想関数の中継ぎ (_ZThn… と _ZTv…) の ret だけは thunk にしないので、C++ はアセンブリのところで直す
cat > "$out/bin/c++" <<EOF
#!/bin/sh
o= c= p=
for a; do
  if [ "\$p" = -o ]; then o=\$a; fi
  if [ "\$a" = -c ]; then c=1; fi
  p=\$a
done
if [ -z "\$c" ] || [ -z "\$o" ]; then exec $clangxx $target "\$@"; fi
set -e
$clangxx $target "\$@" -S -o "\$o.raw"
sed 's/^[[:space:]]*retq[[:space:]]*\$/	jmp	__x86_return_thunk/' "\$o.raw" > "\$o.s"
exec $clang $target -Wno-unused-command-line-argument -c -x assembler "\$o.s" -o "\$o"
EOF
chmod +x "$out/bin/c++"
lld=$(tool rust-lld ld.lld)
case $lld in *rust-lld) lld="$lld -flavor gnu" ;; esac
wrap ld "$lld"
for t in ar nm strip; do p=$(tool llvm-$t); wrap $t "$p"; done
p=$(tool llvm-objcopy rust-objcopy)
wrap objcopy "$p"

# ソース
if [ "$(git -C "$src" rev-parse HEAD 2>/dev/null || true)" != "$COMMIT" ]; then
  rm -rf "$src"
  git init -q "$src"
  git -C "$src" fetch -q --depth 1 "$URL" "$COMMIT"
  git -C "$src" checkout -q FETCH_HEAD
  [ "$(git -C "$src" rev-parse HEAD)" = "$COMMIT" ]
fi
# 直すところ (bar1-reuse.patch: BAR1 の写しをやめても残る表。番地が鍵なので、アロケータしだいでふえつづける。
# semsurf-size.patch: semaphore surface の写した大きさを聞けるように。no-snoop.patch: GPU の DMA に、いつも CPU のキャッシュを見せる)
for p in "$here"/*.patch; do
  git -C "$src" apply -R --check "$p" 2>/dev/null || git -C "$src" apply "$p"
done

# 建て方がかわったら、はじめから (make は引数を見ない)
if ! cat "$out/bin/cc" "$out/bin/c++" | cmp -s - "$out/how"; then
  rm -rf "$src/src/nvidia/_out" "$src/src/nvidia-modeset/_out"
  cat "$out/bin/cc" "$out/bin/c++" > "$out/how"
fi
# 2 つの部品。だれがいつ建てたかは入れない (入れるのは版だけ)
for d in nvidia nvidia-modeset; do
  (cd "$src/src/$d" && make -j"$jobs" TARGET_OS=Linux TARGET_ARCH=x86_64 NV_BUILD_USER=ai NV_BUILD_HOST=aios DATE="echo aios" CC="$out/bin/cc" CXX="$out/bin/c++" LD="$out/bin/ld" AR="$out/bin/ar" NM="$out/bin/nm" OBJCOPY="$out/bin/objcopy" STRIP="$out/bin/strip") > "$out/$d.log" 2>&1 || {
    grep -E "error|Error" "$out/$d.log" | head -20 >&2
    echo "build.sh: $d が建たない ($out/$d.log)" >&2
    exit 1
  }
done
rm_o=$src/src/nvidia/_out/Linux_x86_64/nv-kernel.o
# nvstatusToString は両方にあるので、画面のほうは中だけのものに
"$out/bin/objcopy" --localize-symbol=nvstatusToString "$src/src/nvidia-modeset/_out/Linux_x86_64/nv-modeset-kernel.o" "$out/nvkms.o"

# つなぎ: 部品と同じ決まり (浮動小数なし、red zone なし、上の 2 GiB) で、ヘッダーもそれぞれの部品のもの
flags="-O2 -Wall -Wno-unused-parameter -Werror=implicit-function-declaration -Werror=incompatible-pointer-types -std=gnu11
  -ffreestanding -fno-strict-aliasing -fno-omit-frame-pointer -fno-stack-protector -fno-common -fno-pic -msoft-float -mno-red-zone
  -mcmodel=kernel -mno-mmx -mno-sse -mno-sse2 -fcf-protection=full -ffunction-sections -fdata-sections -I$here"
common="-DNV_LINUX -DNV_X86_64 -DNV_ARCH_BITS=64 -I$src/src/common/sdk/nvidia/inc -I$src/src/common/inc -I$src/src/common/shared/inc"
port="-DPORT_IS_KERNEL_BUILD=1 -DPORT_IS_CHECKED_BUILD=0 -DPORT_MODULE_atomic=1 -DPORT_MODULE_core=1 -DPORT_MODULE_cpu=1 -DPORT_MODULE_memory=1 -DPORT_ATOMIC_64_BIT_SUPPORTED=1"
rmi="$common $port -DNVRM -D_LANGUAGE_C -D__NO_CTYPE -include $src/src/common/sdk/nvidia/inc/cpuopsys.h -I$src/src/nvidia/arch/nvalloc/unix/include -I$src/src/nvidia/inc/libraries -I$src/src/nvidia/inc/kernel -I$src/src/nvidia/inc -I$src/src/nvidia/arch/nvalloc/common/inc -I$src/src/nvidia/interface"
kmsi="$common -I$src/src/nvidia-modeset/os-interface/include -I$src/src/nvidia-modeset/kapi/interface -I$src/src/nvidia-modeset/interface -I$src/src/common/unix/common/inc -I$src/src/common/inc/displayport -I$src/src/nvidia/arch/nvalloc/unix/include"
"$out/bin/cc" $flags $rmi -c "$here/os.c" -o "$out/os.o"
"$out/bin/cc" $flags $kmsi -c "$here/kms.c" -o "$out/kms.o"
"$out/bin/cc" $flags $kmsi -c "$here/drm.c" -o "$out/drm.o"
"$out/bin/cc" $flags -c "$here/none.c" -o "$out/none.o"
"$out/bin/cc" $flags -c "$here/fmt.c" -o "$out/fmt.o"

# 1 つに。外に見せるのは aios_nv_ のものだけ (カーネルの名前とぶつからないように)
"$out/bin/ld" -r -o "$out/all.o" "$rm_o" "$out/nvkms.o" "$out/os.o" "$out/kms.o" "$out/drm.o" "$out/none.o" "$out/fmt.o"
"$out/bin/objcopy" --wildcard --keep-global-symbol='aios_nv_*' "$out/all.o" "$out/nvidia.o"
rm "$out/all.o"
# 決まっていない名前は、aikernel の口 (nvidia.rs)、コンパイラの 4 つ、分岐の thunk だけ
bad=$("$out/bin/nm" -u "$out/nvidia.o" | awk '{print $NF}' | grep -vE '^(aios_nv_.*|mem(cpy|move|set|cmp)|__x86_(return_thunk|indirect_thunk_r11))$' || true)
if [ -n "$bad" ]; then
  echo "build.sh: つなぎにないもの:" $bad >&2
  exit 1
fi
echo "$out/nvidia.o (RM $VERSION, $(wc -c < "$out/nvidia.o" | tr -d ' ') bytes)"
