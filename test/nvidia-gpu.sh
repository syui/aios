#!/bin/sh
# ほんものの NVIDIA の GPU をカーネルに持たせて、nvidia-smi を動かす (doc/kernel.md の「NVIDIA の GPU のドライバ」)。x86_64 の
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
# ok か FAIL を 1 行ずつ。終了コードは、しくじった数。ログは $TMPDIR/nvidia-gpu/log
set -eu
[ $# -ge 3 ] || { sed -n '2,14p' "$0"; exit 2; }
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
for l in $(ldd root/usr/bin/* "$ml" | grep -oE '/[^ ):]+\.so[^ ):]*' | sort -u) "$ml"; do cp -nL "$l" root/usr/lib/; done
truncate -s 512M root.img && mkfs.ext4 -q -b 4096 -d root root.img

# 打つもの。@文字 は、それが出るまで待つ
cat > cmds <<'C'
@ is running, RM
nvidia-smi -L; nvidia-smi && echo smi:$?
@smi:0
i=0; while [ $i -lt 100 ]; do nvidia-smi > /tmp/o || echo bad; i=$((i+1)); done; echo runs:$i
@runs:100
for i in 1 2 3 4 5 6 7 8; do nvidia-smi -L & done; wait; echo many:$?
@many:0
sleep 15; nvidia-smi --query-gpu=pstate,power.draw,memory.used --format=csv,noheader; echo idle:$?
@idle:0
C
rm -f in && mkfifo in && exec 3<>in
timeout 120 qemu-system-x86_64 -M q35,accel=kvm -cpu host -smp 4 -m 4G -nographic -monitor none -no-reboot -kernel "$kernel" \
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
check "no errors" "-^bad|Xid|is not there yet|panic: |Assertion failed"
echo "nvidia-gpu: $fail failed ($dir/log)"
exit $fail
