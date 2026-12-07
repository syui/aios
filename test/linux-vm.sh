#!/bin/sh
# ロボット (test/sysdiff.c) の手本にする Linux を、このマシンのカーネルでなく、kernel.org の最新の安定版にする:
# arm64 の Linux を小さな設定 (test/linux.config) で作り、aios と同じ QEMU の virt で起こして、その中で動かす。
#   test/linux-vm.sh version [latest|mainline|X.Y.Z|X.Y-rcN]
#                                                 kernel.org の latest_stable (mainline なら mainline の X.Y-rcN。
#                                                 または X.Y.Z、X.Y-rcN) の版。rc の tarball は git.kernel.org から
#                                                 (kernel.org は rc の sha256 を出さないので、HTTPS で取るだけ)
#   test/linux-vm.sh build [latest|X.Y.Z]        作る (できていればそのまま)。Image のパスを出す
#   test/linux-vm.sh run IMAGE SYSDIFF CASES OPS home|tmp OUT
#                                                 sysdiff (aarch64 の静的なもの) を nobody で、home なら ext4、
#                                                 tmp なら tmpfs で動かし、出力を OUT に (終わりの番号は sysdiff の)
#   test/linux-vm.sh exec [latest|X.Y.Z] PROG [ARG...]
#                                                 テストのプログラム (aarch64 の静的なもの) を nobody で動かして出力を出す。
#                                                 /work は ext4、/tmp は tmpfs (たとえば pipeslots /work/.ps)
#   test/linux-vm.sh rootexec [latest|X.Y.Z] PROG [ARG...]
#                                                 exec と同じを root で (AppArmor の test/apparmor.c)
# LINUX_FILES="NAME=FILE ..." で exec / rootexec の initramfs に /NAME を足す (実行できるものは実行できるまま。
# test/nftables.c の /nft など)
# LINUX_EFI=1 なら QEMU の UEFI のファームウェア (AAVMF / edk2。bin/run.sh と同じものを探す。変数はそのたびに
# まっさらなもの) から -kernel を起こす (UEFI のランタイムサービスと efivarfs: test/efivarfs.c)。LINUX_ACPI=1 も
# あれば ACPI を入れて (DTB なし。UEFI の機械と同じ: test/acpi.c と aios の test/acpi-boot.sh)
# LINUX_NET=P1,P2 なら virtio-net を QEMU のユーザーネットワークにつなぎ (ip=dhcp で 10.0.2.15)、ホストの
# 127.0.0.1:P1 を中の TCP 7001 へ、P2 を UDP 7002 へ (aios の bin/run.sh の AIOS_FWD と同じ。test/nfteval.c)
# QEMU の CPU は LINUX_CPU (既定 max)、数は LINUX_SMP (既定 1)。速さをくらべるとき (aish の bench) は aios の VM と同じ
# cortex-a72 にする
# LINUX_WORK_SIZE は /work の ext4 の大きさ (既定 1G)、LINUX_WORK_DIR はその中身にするディレクトリ (mkfs.ext4 -d。
# ふだんのしごとの test/workload.sh の道具と zig の tarball など)
# LINUX_QEMU_ARGS は QEMU にそのまま足す (aios の bin/run.sh の AIOS_QEMU_ARGS と同じ。PCI の装置: test/pci.c)。
# LINUX_DISK は作業用のディスクをつなぐ装置 (既定 virtio-blk-device。virtio-blk-pci,addr=2 なら PCI の 00:02.0: aios の
# AIOS_VIRTIO=pci と virtioN の番号をそろえる。test/virtio.c)
# 置き場は build/linux/ (VERSION/Image と、作るときのソースと tarball。作ったらソースは消す)。
# 作るのに要るもの: aarch64-linux-gnu-gcc、make、flex、bison、bc、curl、xz。動かすのに qemu-system-aarch64、mkfs.ext4、debugfs
set -e
top=$(cd "$(dirname "$0")/.." && pwd)
dir=$top/build/linux
cross=${CROSS_COMPILE:-aarch64-linux-gnu-}

version() {
  case "${1:-latest}" in
  mainline)
    v=$(curl -fsS --max-time 30 https://www.kernel.org/releases.json 2>/dev/null |
      python3 -c 'import json,sys; print(next(r["version"] for r in json.load(sys.stdin)["releases"] if r["moniker"] == "mainline"))' 2>/dev/null) || v=
    [ -n "$v" ] || { echo "linux-vm: cannot reach kernel.org for the mainline version" >&2; exit 1; }
    echo "$v" ;;
  latest)
    v=$(curl -fsS --max-time 30 https://www.kernel.org/releases.json 2>/dev/null |
      python3 -c 'import json,sys; print(json.load(sys.stdin)["latest_stable"]["version"])' 2>/dev/null) || v=
    # kernel.org に届かなければ、作ってあるいちばん新しいもの
    [ -n "$v" ] || v=$(ls -1 "$dir" 2>/dev/null | grep -E '^[0-9]+\.[0-9]+' | while read -r x; do [ -s "$dir/$x/Image" ] && echo "$x"; done | sort -V | tail -1)
    if [ -z "$v" ]; then
      echo "linux-vm: cannot reach kernel.org, and no Linux is built yet" >&2
      exit 1
    fi
    echo "$v" ;;
  *) echo "$1" ;;
  esac
}

build() {
  v=$(version "$1")
  out=$dir/$v
  # 設定 (test/linux.config) が同じなら、作ってあるものをそのまま
  sum=$(sha256sum "$top/test/linux.config" | cut -d' ' -f1)
  if [ -s "$out/Image" ] && [ "$(cat "$out/config.sha256" 2>/dev/null)" = "$sum" ]; then
    echo "$out/Image"
    return
  fi
  mkdir -p "$out"
  # 15 分ほどかかる。終わるまで何も出さないと、作っているのか止まっているのかわからないので知らせる (stderr)
  if [ -s "$out/Image" ]; then
    echo "linux-vm: building Linux $v again: test/linux.config changed (about 15 minutes)" >&2
  else
    echo "linux-vm: building Linux $v (about 15 minutes)" >&2
  fi
  t0=$(date +%s)
  major=${v%%.*}
  tar=$dir/linux-$v.tar.xz
  case $v in
  *-rc*)
    # rc は git.kernel.org のタグの tarball (gzip。sha256 の一覧はない)
    tar=$dir/linux-$v.tar.gz
    if [ ! -s "$tar" ]; then
      curl -fsSL --max-time 1800 -o "$tar.part" "https://git.kernel.org/torvalds/t/linux-$v.tar.gz"
      gzip -t "$tar.part"
      mv "$tar.part" "$tar"
    fi ;;
  esac
  if [ ! -s "$tar" ]; then
    curl -fsSL --max-time 900 -o "$tar.part" "https://cdn.kernel.org/pub/linux/kernel/v$major.x/linux-$v.tar.xz"
    want=$(curl -fsS --max-time 60 "https://cdn.kernel.org/pub/linux/kernel/v$major.x/sha256sums.asc" | awk -v f="linux-$v.tar.xz" '$2 == f { print $1 }')
    got=$(sha256sum "$tar.part" | cut -d' ' -f1)
    if [ -z "$want" ] || [ "$want" != "$got" ]; then
      echo "linux-vm: linux-$v.tar.xz: sha256 $got, kernel.org says ${want:-nothing}" >&2
      rm -f "$tar.part"
      exit 1
    fi
    mv "$tar.part" "$tar"
  fi
  src=$dir/src-$v
  obj=$dir/obj-$v
  rm -rf "$src" "$obj"
  mkdir -p "$src" "$obj"
  case $tar in *.gz) tar -xzf "$tar" -C "$src" --strip-components=1 ;; *) tar -xJf "$tar" -C "$src" --strip-components=1 ;; esac
  mk() { make -s -C "$src" O="$obj" ARCH=arm64 CROSS_COMPILE="$cross" "$@"; }
  mk tinyconfig >/dev/null
  cat "$top/test/linux.config" >> "$obj/.config"
  mk olddefconfig >/dev/null
  # 設定に入らなかったもの (名前が変わった、たりないものがある) を知らせる
  grep '^CONFIG_' "$top/test/linux.config" | while IFS= read -r l; do
    grep -qx "$l" "$obj/.config" || echo "linux-vm: $l did not stick" >&2
  done
  echo "linux-vm: compiling (make -j$(nproc) Image)" >&2
  mk -j"$(nproc)" Image
  cp "$obj/arch/arm64/boot/Image" "$out/Image"
  cp "$obj/.config" "$out/config"
  echo "$sum" > "$out/config.sha256"
  rm -rf "$src" "$obj" "$tar"
  echo "linux-vm: built $out/Image in $(( $(date +%s) - t0 )) s" >&2
  echo "$out/Image"
}

# initramfs (newc の cpio) を python で: /init、/sysdiff、/cases.txt、/args (OPS と home|tmp)
initramfs() {
  python3 - "$@" <<'EOF'
import os, sys
out, files = sys.argv[1], sys.argv[2:]
def entry(name, mode, data, ino):
    hdr = "070701" + "".join("%08X" % x for x in (ino, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name) + 1, 0))
    b = hdr.encode() + name.encode() + b"\0"
    b += b"\0" * (-len(b) % 4) + data
    return b + b"\0" * (-len(b) % 4)
blob, ino = b"", 1
for d in ("dev", "proc", "sys", "tmp", "work"):
    blob += entry(d, 0o40755, b"", ino); ino += 1
for f in files:
    name, path = f.split("=", 1)
    data = open(path, "rb").read() if path != "-" else b""
    mode = 0o100755 if name in ("init", "sysdiff", "prog") or (path != "-" and os.access(path, os.X_OK)) else 0o100644
    blob += entry(name, mode, data, ino); ino += 1
blob += entry("TRAILER!!!", 0, b"", 0)
open(out, "wb").write(blob)
EOF
}

run() {
  image=$1 sysdiff=$2 cases=$3 ops=$4 fs=$5 out=$6
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  printf '%s %s\n' "$ops" "$fs" > "$tmp/args"
  boot "$image" sysdiff="$sysdiff" cases.txt="$cases" args="$tmp/args"
  st=$(debugfs -R "cat /status" "$tmp/work.img" 2>/dev/null | tr -d '\n')
  debugfs -R "dump /out.txt $out" "$tmp/work.img" >/dev/null 2>&1 || true
  if [ ! -s "$out" ] || [ -z "$st" ]; then
    echo "linux-vm: sysdiff did not finish in the VM; serial:" >&2
    tail -20 "$tmp/serial" >&2
    exit 2
  fi
  debugfs -R "cat /err.txt" "$tmp/work.img" 2>/dev/null | tail -3 >&2
  exit "$st"
}

# /init を作り (test/linux-init.c。aarch64 の静的なもの)、initramfs (NAME=FILE ...) と 1 GiB の ext4 で起こす。
# $tmp に work.img と serial が残る
boot() {
  image=$1
  shift
  init=$dir/init
  if [ ! -s "$init" ] || [ "$top/test/linux-init.c" -nt "$init" ]; then
    zig=${ZIG:-$(ls "$top"/build/zig/*/zig 2>/dev/null | head -1)}
    if [ -n "$zig" ]; then
      "$zig" cc -target aarch64-linux-musl -O2 -static -s -o "$init" "$top/test/linux-init.c"
    else
      aarch64-linux-gnu-gcc -O2 -static -s -o "$init" "$top/test/linux-init.c"
    fi
  fi
  initramfs "$tmp/initrd" init="$init" "$@"
  # ext4 は aios のディスクと同じく 4 KiB のブロックで (小さなものの既定は 1 KiB)
  truncate -s "${LINUX_WORK_SIZE:-1G}" "$tmp/work.img"
  mkfs.ext4 -q -F -b 4096 -E root_owner=0:0 ${LINUX_WORK_DIR:+-d "$LINUX_WORK_DIR"} "$tmp/work.img"
  machine=virt
  set --
  if [ -n "${LINUX_EFI:-}" ]; then
    efi_code=
    for f in "${AIOS_EFI_CODE:-}" /usr/share/AAVMF/AAVMF_CODE.no-secboot.fd /usr/share/AAVMF/AAVMF_CODE.fd \
      /usr/share/edk2/aarch64/QEMU_CODE.fd /usr/share/edk2-armvirt/aarch64/QEMU_CODE.fd /usr/share/qemu/edk2-aarch64-code.fd; do
      [ -n "$f" ] && [ -f "$f" ] && { efi_code=$f; break; }
    done
    [ -n "$efi_code" ] || { echo "linux-vm: LINUX_EFI=1 but no UEFI firmware (AAVMF / edk2)" >&2; exit 2; }
    vars=$(echo "$efi_code" | sed 's/CODE\(\.[a-z-]*\)\{0,1\}\.fd$/VARS.fd/; s/-code\.fd$/-vars.fd/')
    if [ "$vars" != "$efi_code" ] && [ -f "$vars" ]; then
      cp "$vars" "$tmp/vars.fd"
    else
      truncate -s "$(wc -c < "$efi_code")" "$tmp/vars.fd"
    fi
    # ACPI を切ると、ファームウェアは QEMU の DTB を渡す (aios と同じ)。LINUX_ACPI=1 なら ACPI の表だけ
    machine=virt,acpi=off
    [ -n "${LINUX_ACPI:-}" ] && machine=virt,acpi=on
    set -- -drive if=pflash,format=raw,readonly=on,file="$efi_code" -drive if=pflash,format=raw,file="$tmp/vars.fd"
  fi
  append="console=ttyAMA0 rdinit=/init quiet"
  if [ -n "${LINUX_NET:-}" ]; then
    p1=${LINUX_NET%%,*} p2=${LINUX_NET#*,}
    set -- "$@" -netdev "user,id=n0,hostfwd=tcp:127.0.0.1:$p1-:7001,hostfwd=udp:127.0.0.1:$p2-:7002" \
      -device virtio-net-device,netdev=n0 -global virtio-mmio.force-legacy=false
    append="$append ip=dhcp"
  else
    # -netdev がないと QEMU は PCIe に virtio-net-pci を足す (aios の VM にはない: test/pci.c の /sys/bus/pci)
    set -- "$@" -nic none
  fi
  timeout 1800 qemu-system-aarch64 -M "$machine" -cpu "${LINUX_CPU:-max}" -m 2G -smp "${LINUX_SMP:-1}" -nographic -no-reboot "$@" ${LINUX_QEMU_ARGS:-} \
    -kernel "$image" -initrd "$tmp/initrd" -append "$append" \
    -drive file="$tmp/work.img",if=none,format=raw,id=hd0 -device "${LINUX_DISK:-virtio-blk-device}",drive=hd0 \
    > "$tmp/serial" 2>&1 || true
}

exec_prog() {
  mode=$1
  image=$(build "$2")
  prog=$3
  shift 3
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  echo "$mode $*" > "$tmp/args"
  # shellcheck disable=SC2086
  boot "$image" prog="$prog" args="$tmp/args" ${LINUX_FILES:-}
  st=$(debugfs -R "cat /status" "$tmp/work.img" 2>/dev/null | tr -d '\n')
  debugfs -R "cat /out.txt" "$tmp/work.img" 2>/dev/null
  debugfs -R "cat /err.txt" "$tmp/work.img" 2>/dev/null >&2
  if [ -z "$st" ]; then
    echo "linux-vm: the program did not finish in the VM; serial:" >&2
    tail -20 "$tmp/serial" >&2
    exit 2
  fi
  exit "$st"
}

case "$1" in
version) version "$2" ;;
build) build "$2" ;;
run) shift; run "$@" ;;
exec | rootexec) exec_prog "$@" ;;
*) sed -n '2,13p' "$0" >&2; exit 2 ;;
esac
