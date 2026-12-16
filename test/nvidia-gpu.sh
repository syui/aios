#!/bin/sh
# ほんものの NVIDIA の GPU をカーネルに持たせて、nvidia-smi と、画面なしの Vulkan を動かす (doc/kernel.md の「NVIDIA の GPU のドライバ」)。x86_64 の
# Linux の、IOMMU と KVM のある機械で、root で:
#   test/nvidia-gpu.sh KERNEL SH PCI...
#     KERNEL  AIOS_NVIDIA をつけてビルドしたカーネル
#     SH      静的なシェル (x86_64-unknown-linux-musl の aish)
#     PCI     GPU と、その音の口の場所 (例: 0000:05:00.0 0000:05:00.1)。先に vfio-pci につないでおく (GPU を使っている
#             ドライバと画面は止まる)。/sys/bus/pci/devices/PCI で:
#               echo vfio-pci > driver_override; echo PCI > driver/unbind; echo PCI > /sys/bus/pci/drivers_probe
#             同じ IOMMU の組 (iommu_group/devices) に、ほかの装置がないこと
#   要るもの: qemu-system-x86_64、mkfs.ext4、同じ版の nvidia-smi と libnvidia-ml と GSP のファームウェア (Arch なら nvidia-utils と
#   linux-firmware-nvidia か nvidia-open)
# Vulkan は、Linux の答えと比べる。GPU がまだ Linux の NVIDIA のドライバにあるときに、先に (root で):
#   test/nvidia-draw/build.sh DRAW; test/nvidia-gpu.sh record DIR DRAW
# と覚えておき、上のものを VULKAN=DIR をつけて走らせる (vulkaninfo と Vulkan のローダが要る)
# ok か FAIL を 1 行ずつ。終了コードは、しくじった数。ログは $TMPDIR/nvidia-gpu/log
set -eu
[ $# -ge 3 ] || { sed -n '2,17p' "$0"; exit 2; }
# 層 (Mesa のものなど) は両方なしで。/dev/dri (nvidia-drm) は aikernel にまだないので、Linux でも隠す
vk="env -i PATH=/usr/bin HOME=/tmp XDG_RUNTIME_DIR=/tmp VK_LOADER_LAYERS_DISABLE='~all~' VK_DRIVER_FILES=/usr/share/vulkan/icd.d/nvidia_icd.json"
if [ "$1" = record ]; then
  mkdir -p "$2" && cp "$3" "$2/draw"
  cd "$2"
  unshare -m sh -c "mount -t tmpfs none /dev/dri 2>/dev/null; $vk ./draw 300 > draw.txt 2>&1; $vk vulkaninfo > info.txt 2>&1" || true
  cat draw.txt
  wc -l info.txt
  exit
fi
vulkan=${VULKAN:+$(realpath "$VULKAN")}
kernel=$(realpath "$1") sh=$(realpath "$2")
shift 2
version=$(sed -n 's/^VERSION=//p' "$(dirname "$0")/../kernel/nvidia/build.sh" 2>/dev/null || true)
: "${version:=$(nvidia-smi --version 2>/dev/null | sed -n 's/^NVIDIA-SMI version *: //p')}"
dir=${TMPDIR:-/tmp}/nvidia-gpu
rm -rf "$dir" && mkdir -p "$dir/root" && cd "$dir"

slot=0 devs= multi=,multifunction=on
for d in "$@"; do
  [ "$(basename "$(readlink "/sys/bus/pci/devices/$d/driver")")" = vfio-pci ] || { echo "$d is not bound to vfio-pci" >&2; exit 2; }
  devs="$devs -device vfio-pci,host=$d,bus=gpu,addr=0.$slot$multi"
  slot=$((slot + 1)) multi=
done

# ルートのファイルシステム: シェルと、ホストの nvidia-smi とそのライブラリ、ファームウェア
fw=lib/firmware/nvidia/$version
mkdir -p root/bin root/dev root/proc root/sys root/tmp root/etc root/usr/bin root/usr/lib "root/$fw"
ln -s usr/lib root/lib64
cp "$sh" root/bin/sh && chmod 755 root/bin/sh
for f in /usr/lib/firmware/nvidia/"$version"/*.bin; do cp -L "$f" "root/$fw/"; done
for b in nvidia-smi sleep grep; do cp -L "$(command -v $b)" root/usr/bin/; done
ml=$(ldconfig -p | sed -n 's/.*libnvidia-ml.so.1 (.*x86-64.*=> //p' | head -1)
for l in $(ldd root/usr/bin/* "$ml" | grep -oE '/[^ ):]+\.so[^ ):]*' | sort -u) "$ml"; do cp -uL "$l" root/usr/lib/; done
if [ -n "$vulkan" ]; then
  mkdir -p root/usr/share/vulkan/icd.d root/usr/share/vulkan/implicit_layer.d root/usr/share/nvidia root/usr/share/glvnd/egl_vendor.d root/usr/share/egl
  cp "$vulkan/draw" "$(command -v vulkaninfo)" /usr/bin/env /usr/bin/cat root/usr/bin/
  cp /usr/share/vulkan/icd.d/nvidia_icd.json root/usr/share/vulkan/icd.d/
  cp /usr/share/vulkan/implicit_layer.d/nvidia_*.json root/usr/share/vulkan/implicit_layer.d/
  cp -r /usr/share/nvidia/. root/usr/share/nvidia/
  # ICD は、画面を使わなくても EGL を始める。始まらないと vkCreateInstance を出さない
  cp /usr/share/glvnd/egl_vendor.d/10_nvidia.json root/usr/share/glvnd/egl_vendor.d/
  cp -r /usr/share/egl/egl_external_platform.d root/usr/share/egl/
  # ICD が dlopen するもの (libnvidia-glcore、-gpucomp、-glvkspirv、-rtcore、-tls ...)。CUDA や動画のものはいらない
  for l in /usr/lib/libGLX_nvidia.so.0 /usr/lib/libvulkan.so.1 /usr/lib/libEGL.so.1 /usr/lib/libEGL_nvidia.so.0 /usr/lib/libnvidia-egl-*.so.1 $(ls /usr/lib/libnvidia-*.so."$version" | grep -vE 'opencl|ptxjit|nvvm|encode|fbc|opticalflow|container|gtk|wayland'); do
    cp -uL "$l" root/usr/lib/
    for d in $(ldd "$l" | grep -oE '/[^ ):]+\.so[^ ):]*' | sort -u); do cp -uL "$d" root/usr/lib/; done
  done
  for d in $(ldd root/usr/bin/vulkaninfo root/usr/bin/draw root/usr/bin/env | grep -oE '/[^ ):]+\.so[^ ):]*' | sort -u); do cp -uL "$d" root/usr/lib/ || true; done
fi
truncate -s 2G root.img && mkfs.ext4 -q -b 4096 -d root root.img

# 打つもの。@文字 は、それが出るまで待つ
cat > cmds <<'C'
@ is running, RM
nvidia-smi -L; nvidia-smi && echo smi:$?
@smi:0
C
# vulkaninfo は先に: 映していないモニタには、少したつと眠って線を切るものがある
[ -z "$vulkan" ] || cat >> cmds <<C
echo "== info"; $vk vulkaninfo > /tmp/info 2>&1; echo vulkaninfo:\$?; cat /tmp/info; echo "== end"; echo shown:\$?
@shown:0
C
cat >> cmds <<'C'
i=0; while [ $i -lt 100 ]; do nvidia-smi > /tmp/o || echo bad; i=$((i+1)); done; echo runs:$i
@runs:100
for i in 1 2 3 4 5 6 7 8; do nvidia-smi -L || echo bad & done; wait; echo many:$?
@many:0
sleep 15; nvidia-smi --query-gpu=pstate,power.draw,memory.used --format=csv,noheader; echo idle:$?
@idle:0
C
[ -z "$vulkan" ] || cat >> cmds <<C
echo "== draw"; $vk draw 300; echo draw:\$?
@draw:
i=0; while [ \$i -lt 20 ]; do $vk draw 100 > /tmp/o 2>&1 || { echo bad; cat /tmp/o; }; i=\$((i+1)); done; echo draws:\$i
@draws:20
for i in 1 2 3 4; do $vk draw 300 > /tmp/o\$i 2>&1 || echo bad & done; wait; echo "== four"; cat /tmp/o1 /tmp/o2 /tmp/o3 /tmp/o4; echo "== done"; echo four:\$?
@four:0
f() { sleep 2; echo "\$1 \$(grep MemFree /proc/meminfo | grep -oE '[0-9]+') \$(grep -oE '"used":[0-9]+' /proc/ai/heap | grep -oE '[0-9]+')"; }; f left1; i=0; while [ \$i -lt 200 ]; do $vk draw 1 > /tmp/o 2>&1 || echo bad; i=\$((i+1)); done; f left2; echo leak:\$?
@leak:0
sleep 15; nvidia-smi --query-gpu=pstate,memory.used --format=csv,noheader; echo after:\$?
@after:0
C
rm -f in && mkfifo in && exec 3<>in
timeout 400 qemu-system-x86_64 -M q35,accel=kvm -cpu host -smp 4 -m 4G -nographic -monitor none -no-reboot -kernel "$kernel" \
  -append "console=ttyS0 root=/dev/vda init=/bin/sh" -drive file=root.img,if=none,id=d,format=raw,snapshot=on \
  -device virtio-blk-pci,drive=d -device pcie-root-port,id=gpu,chassis=1,slot=1 $devs < in > log 2>&1 &
qemu=$!
while IFS= read -r l; do
  case $l in
  @*) while kill -0 $qemu 2>/dev/null && ! grep -qaF -e "${l#@}" -e "panic: " log; do sleep 0.2; done ;;
  *) printf '%s\r' "$l" >&3; sleep 0.3 ;;
  esac
done < cmds
kill $qemu 2>/dev/null || true
wait $qemu || true

fail=0
check() { # 名前、ログにあるべきもの (- で始まればないはずのもの)
  case $2 in
  -*) if grep -qaE -e "${2#-}" log; then r=1; else r=0; fi ;;
  *) if grep -qaE -e "$2" log; then r=0; else r=1; fi ;;
  esac
  if [ $r = 0 ]; then echo "ok $1"; else echo "FAIL $1"; fail=$((fail + 1)); fi
}
check "the GPU starts" "^nvidia: .* is running, RM $version"
check "nvidia-smi" "^smi:0"
check "100 runs" "^runs:100"
check "8 at once" "^many:0"
check "the idle GPU slows down" "^P8, "
if [ -n "$vulkan" ]; then
  tr -d '\r' < log > text
  same() { # 名前、draw の行のはじめ
    a=$(sed -n '/^== draw$/,$p' text | sed -n "s/^$2: //p" | head -1) b=$(sed -n "s/^$2: //p" "$vulkan/draw.txt")
    if [ -n "$a" ] && [ "$a" = "$b" ]; then echo "ok $1 ($a)"; else echo "FAIL $1 (${a:-nothing}, Linux $b)"; fail=$((fail + 1)); fi
  }
  same "the same picture as Linux" image
  same "the same numbers as Linux" numbers
  same "the same copy to host memory as Linux" "host memory"
  sed -n 's/^time: /   aikernel: /p' text | head -1
  sed -n 's/^time: /   Linux:    /p' "$vulkan/draw.txt"
  # ちがってよいもの: GPU のつながるところ (VM の中の番地)、いま空いているメモリ、機械のメモリの大きさ (2つめのヒープ)、
  # いま映しているモニタ (Linux の NVKMS は起動のときの画面を映しなおす。VM の GPU にはその画面がない)
  plain() { sed '/memoryHeaps\[1\]/{n;d;}' | grep -vE 'pci(Domain|Bus|Device|Function) |budget = |usage  = |currentDisplay = '; }
  sed -n '/^vulkaninfo:/,/^== end/p' text | sed '1d;$d' | plain > info.aikernel
  plain < "$vulkan/info.txt" > info.linux
  if [ -s info.linux ] && diff info.linux info.aikernel > info.diff; then echo "ok the same vulkaninfo as Linux ($(wc -l < info.linux) lines)"; else echo "FAIL the same vulkaninfo as Linux: $(grep -c '^[<>]' info.diff) lines differ ($dir/info.diff)"; fail=$((fail + 1)); fi
  check "20 more drawings" "^draws:20"
  want=$(grep '^image: ' "$vulkan/draw.txt" || echo none)
  n=$(sed -n '/^== four$/,/^== done$/p' text | grep -cxF "$want" || true)
  if [ "$n" = 4 ]; then echo "ok 4 drawings at once, all the same"; else echo "FAIL 4 drawings at once: $n of 4 are the same as Linux"; fail=$((fail + 1)); fi
  # 200 回のあいだに、空きページとカーネルのヒープがどれだけ動いたか (KB と バイト)
  set -- $(sed -n 's/^left[12] //p' text)
  if [ $# = 4 ] && [ $(($1 - $3)) -lt 200 ] && [ $(($4 - $2)) -lt 100000 ]; then echo "ok nothing left in the kernel after 200 runs ($(($1 - $3)) KB of pages, $(($4 - $2)) bytes of heap)"; else echo "FAIL memory left in the kernel after 200 runs: $*"; fail=$((fail + 1)); fi
  check "nothing left on the GPU" "^P8, [0-9] MiB|^P8, [12][0-9] MiB"
fi
check "no errors" "-^bad|^FAIL|Xid|is not there yet|panic: |Assertion failed"
echo "nvidia-gpu: $fail failed ($dir/log)"
exit $fail
