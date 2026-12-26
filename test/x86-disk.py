#!/usr/bin/env python3
# x86_64 のカーネルが、root のあるディスクのほかに書かないか、USB のストレージを root にできるか: python3 test/x86-disk.py BUSYBOX
#   BUSYBOX は静的な x86_64 のもの。カーネルはここでビルドする (AIOS_KERNEL に ELF があればそれを)。/dev/kvm が使えれば KVM で
#   ほかの OS のはいった NVMe (GPT に ESP と、読めない中身の区画と、ext4) と、USB のストレージ 2 つ (root の ext4 と ESP のある
#   もの、ただの ext4 のもの) をつないで起こし、触ってはいけないディスクは、終わったあとに 1 バイトも変わっていないことを見る。
#   同じ像を virtio-blk や 2 台の NVMe にもして、2 台めも見えるか、書いてよいか、root にできるかも。
#   USB のコントローラは AIOS_USB (qemu-xhci。usb-ehci で EHCI)。AIOS_QEMU_ARGS は QEMU にそのまま足す。しくじった数を終了コードで
import binascii
import hashlib
import os
import select
import shutil
import struct
import subprocess
import sys
import time
import uuid

top = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
out = os.path.join(top, "build", "x86-disk")
MIB = 1 << 20
ESP, LINUX, MSDATA = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "0FC63DAF-8483-4772-8E79-3D69D8477DE4", "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"
NVME, STICK, OTHER = ("00000000-0000-4000-8000-0000000000%02x" % n for n in (0x10, 0x20, 0x30))

INIT = r"""#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys
echo "root: $(cat /which) on $(grep ' / ' /proc/mounts | cut -d' ' -f1,3)"
echo "boot: $(cat /boot/esp 2>&1)"
echo "disks: $(awk 'NR>2 {print $4}' /proc/partitions | sort | tr '\n' ' ')"
for d in sda sdb vda vdb nvme0n1 nvme1n1; do
  [ -e /dev/$d ] || continue
  if dd if=/dev/zero of=/dev/$d bs=512 seek=40 count=1 conv=notrunc 2>/tmp/e; then w=yes; else w=$(sed -n 's/.*: //p' /tmp/e | head -1); fi
  echo "write $d: $w (ro $(blockdev --getro /dev/$d), $(cat /sys/block/$d/ro))"
done
n=$(cat /count 2>/dev/null); echo $((n+1)) > /count
dd if=/dev/urandom of=/big bs=1M count=24 2>/dev/null; md5sum /big > /big.md5; sync
echo "count: $(cat /count)"
echo 3 > /proc/sys/vm/drop_caches
md5sum -c /big.md5
# tmpfs のファイルの fsync は、ディスクの書き残しを待たない (書かせもしない)。ディスクのファイルの fsync は書く
dirty() { awk '/^Dirty:/ {print $2}' /proc/meminfo; }
# fsync というコマンドは、Ubuntu の busybox にはない
fsync() { dd if=/dev/null of=$1 conv=fsync,notrunc 2>/dev/null; }
mkdir -p /t; mount -t tmpfs t /t; echo x > /t/x; i=0
while [ $i -lt 8 ]; do
  dd if=/dev/zero of=/new bs=1M count=16 2>/dev/null; a=$(dirty); fsync /t/x; b=$(dirty); fsync /new; c=$(dirty)
  [ $a -gt 8000 ] && [ $b -gt 8000 ] && [ $c -lt 1000 ] && echo "fsync: ok" && break
  i=$((i+1)); sleep 0.3
done
rm /new; umount /t
# /boot (USB の FAT) に書くのを待って眠っているあいだに、ほかの CPU から、そのファイルを開いているプロセスをのぞく
if [ -e /k ]; then
  cmp /k /boot/Image && echo "fat again: ok"
elif [ "$(cat /boot/esp)" = stick ] && [ -n "$(sed -n 's,^/dev/sda1 /boot vfat rw.*,y,p' /proc/mounts)" ]; then
  mount -t tmpfs t /tmp; dd if=/dev/urandom of=/k bs=1M count=6 2>/dev/null; echo old > /boot/Image
  (dd if=/k of=/boot/Image.new bs=8k 2>/dev/null; touch /tmp/fin) &
  while [ ! -e /tmp/fin ]; do for p in /proc/[0-9]*; do cat $p/stack; ls -l $p/fd; done > /dev/null 2>&1; ls -l /boot > /dev/null; done
  mv /boot/Image.new /boot/Image; cmp /k /boot/Image && [ ! -e /boot/Image.new ] && echo "fat: ok"
fi
o=$(cat /other 2>/dev/null)
if [ -n "$o" ]; then
  blockdev --setrw /dev/$o && echo hello | dd of=/dev/$o bs=512 seek=40 conv=notrunc 2>/dev/null && echo "setrw: $(dd if=/dev/$o bs=512 skip=40 count=1 2>/dev/null | head -1)"
fi
sync; echo "x86-disk: done"
poweroff -f
"""


def tool(name):
    p = shutil.which(name) or shutil.which(name, path="/usr/sbin:/sbin:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin")
    return p or sys.exit("x86-disk: no %s" % name)


def gpt(path, mib, parts):
    """GPT のディスク。parts は (種類, PARTUUID, MiB, 中身のファイル)。はじめの MiB からつめる"""
    n = mib * MIB // 512
    table, at, where = b"", MIB // 512, []
    for ty, pu, size, data in parts:
        end = at + size * MIB // 512 - 1
        table += uuid.UUID(ty).bytes_le + uuid.UUID(pu).bytes_le + struct.pack("<QQQ", at, end, 0) + bytes(72)
        where.append((at * 512, data))
        at = end + 1
    table = table.ljust(128 * 128, b"\0")
    disk = uuid.uuid4().bytes_le

    def head(me, other, tab):
        h = struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x10000, 92, 0, 0, me, other, 34, n - 34, disk, tab, 128, 128, binascii.crc32(table))
        return (h[:16] + struct.pack("<I", binascii.crc32(h)) + h[20:]).ljust(512, b"\0")

    with open(path, "wb") as f:
        f.truncate(n * 512)
        f.seek(446)
        f.write(struct.pack("<B3sB3sII", 0, b"\0\2\0", 0xee, b"\xff\xff\xff", 1, n - 1))
        f.seek(510)
        f.write(b"\x55\xaa" + head(1, n - 1, 2) + table)
        f.seek((n - 33) * 512)
        f.write(table + head(n - 1, 1, n - 33))
        for off, data in where:
            f.seek(off)
            with open(data, "rb") as g:
                shutil.copyfileobj(g, f)


def make(busybox):
    shutil.rmtree(os.path.join(out, "img"), ignore_errors=True)
    os.makedirs(os.path.join(out, "img"))
    p = lambda n: os.path.join(out, "img", n)

    def ext(name, other):
        root = p(name + ".root")
        for d in ("bin", "boot", "dev", "proc", "sys", "tmp"):
            os.makedirs(os.path.join(root, d))
        shutil.copy(busybox, os.path.join(root, "bin", "busybox"))
        os.chmod(os.path.join(root, "bin", "busybox"), 0o755)
        for f, s in (("init", INIT), ("which", name + "\n"), ("other", other + "\n")):
            open(os.path.join(root, f), "w").write(s)
        os.chmod(os.path.join(root, "init"), 0o755)
        subprocess.run([tool("mke2fs"), "-q", "-F", "-t", "ext4", "-E", "root_owner=0:0", "-d", root, p(name + ".ext4"), "128M"], check=True)
        return p(name + ".ext4")

    def esp(name):
        with open(p(name + ".fat"), "wb") as f:
            f.truncate(40 * MIB)
        subprocess.run([tool("mformat"), "-i", p(name + ".fat"), "-F", "::"], check=True)
        open(p(name + ".txt"), "w").write(name + "\n")
        subprocess.run([tool("mcopy"), "-i", p(name + ".fat"), p(name + ".txt"), "::/esp"], check=True)
        return p(name + ".fat")

    with open(p("c.ntfs"), "wb") as f:
        f.write(b"\xebR\x90NTFS    " + os.urandom(8 * MIB))
    u = lambda base, n: base[:-1] + str(n)
    gpt(p("nvme.img"), 200, [(ESP, u(NVME, 1), 40, esp("win")), (MSDATA, u(NVME, 2), 16, p("c.ntfs")), (LINUX, u(NVME, 3), 128, ext("nvme", ""))])
    gpt(p("stick.img"), 200, [(ESP, u(STICK, 1), 40, esp("stick")), (LINUX, u(STICK, 2), 128, ext("stick", "sdb"))])
    gpt(p("other.img"), 160, [(LINUX, u(OTHER, 1), 128, ext("other", ""))])


def digest(name):
    return hashlib.sha256(open(os.path.join(out, "img", name), "rb").read()).hexdigest()


def kernel():
    if os.environ.get("AIOS_KERNEL"):
        return os.environ["AIOS_KERNEL"]
    env = dict(os.environ, AIOS_INITRD="none", CARGO_TARGET_DIR=os.path.join(out, "target"))
    subprocess.run([os.path.join(top, "bin", "kernel-x86.sh")], env=env, check=True)
    return os.path.join(out, "target", "x86_64-unknown-none", "release", "aios")


USB = ("nvme:nvme", "usb:stick", "usb:other")


def boot(elf, name, args, disks=USB):
    """disks は (つなぎ方:像) を、つなぐ順に"""
    accel = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg")
    img = lambda n: os.path.join(out, "img", n + ".img")
    qemu = ["qemu-system-x86_64", "-M", "q35", "-accel", accel, "-cpu", "host" if accel == "kvm" else "max", "-smp", "4", "-m", "2G", "-nographic", "-no-reboot",
            "-kernel", elf, "-append", "console=ttyS0 " + args,
            "-device", os.environ.get("AIOS_USB", "qemu-xhci")]
    for k, d in enumerate(disks):
        bus, image = d.split(":")
        qemu += ["-drive", "if=none,id=d%d,format=raw,cache=writeback,file=%s" % (k, img(image)),
                 "-device", {"nvme": "nvme,serial=n%d" % k, "usb": "usb-storage,port=%d" % k, "virtio": "virtio-blk-pci"}[bus] + ",drive=d%d" % k]
    p = subprocess.Popen(qemu + os.environ.get("AIOS_QEMU_ARGS", "").split(), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf, end = b"", time.time() + 180
    while time.time() < end and p.poll() is None and b"panic:" not in buf and b"x86-disk: done" not in buf:
        if select.select([p.stdout], [], [], 0.2)[0]:
            buf += os.read(p.stdout.fileno(), 65536)
    try:
        # poweroff で QEMU がおわるまで (書いたものが img にそろう)
        buf += p.communicate(timeout=1 if b"panic:" in buf else 20)[0]
    except subprocess.TimeoutExpired:
        p.kill()
        buf += p.communicate()[0]
    buf = buf.decode(errors="replace").replace("\r", "")
    open(os.path.join(out, name + ".log"), "w").write(buf)
    return buf


def main():
    if len(sys.argv) != 2 or not os.path.isfile(sys.argv[1]):
        print("usage: python3 test/x86-disk.py BUSYBOX   (a static x86_64 busybox)", file=sys.stderr)
        return 2
    make(sys.argv[1])
    elf = kernel()
    bad = 0
    was = {n: digest(n + ".img") for n in ("nvme", "stick", "other")}

    def check(name, log, want, same):
        nonlocal bad
        miss = [w for w in want if w not in log]
        moved = [n for n in same if digest(n + ".img") != was[n]]
        for n in was:
            was[n] = digest(n + ".img")
        ok = not miss and not moved
        print("%s %s" % ("ok" if ok else "FAIL", name))
        bad += not ok
        for w in miss:
            print("   no: " + w)
        for n in moved:
            print("   written to: " + n)
        if not ok:
            print("\n".join("   | " + l for l in log.split("\n")[-40:]))

    stick, linux = STICK[:-1] + "2", NVME[:-1] + "3"
    good = ["/big: OK", "x86-disk: done"]
    log = boot(elf, "usb", "root=PARTUUID=%s rw" % stick.upper())
    check("root on USB by PARTUUID, the NVMe disk is left alone", log,
          ["leaving the NVMe disk alone", "root: stick on /dev/sda2 ext4", "boot: stick", "disks: sda sda1 sda2 sdb sdb1 \n", "write sda: yes (ro 0, 0)",
           "write sdb: Operation not permitted (ro 1, 1)", "count: 1", "fsync: ok", "setrw: hello", "fat: ok"] + good, ["nvme"])
    log = boot(elf, "again", "root=/dev/sda2")
    check("again, by name: what was written is there", log, ["root: stick on /dev/sda2 ext4", "count: 2", "fat again: ok"] + good, ["nvme"])
    log = boot(elf, "hidden", "root=PARTUUID=%s" % linux)
    check("a root on the NVMe disk by PARTUUID is not looked for", log, ["leaving the NVMe disk alone", "block: PARTUUID=%s not found" % linux], ["nvme", "stick", "other"])
    log = boot(elf, "none", "")
    check("no root=: nothing is written", log, ["leaving the NVMe disk alone"], ["nvme", "stick", "other"])
    log = boot(elf, "look", "rd.modules_load=nvme root=PARTUUID=%s" % stick)
    check("rd.modules_load=nvme: the NVMe disk is there, and nothing writes to it", log,
          ["block: the NVMe disk is read-only", "root: stick on /dev/sda2 ext4", "nvme0n1 nvme0n1p1 nvme0n1p2 nvme0n1p3", "write nvme0n1: Operation not permitted (ro 1, 1)", "count: 3"] + good, ["nvme"])
    log = boot(elf, "looked", "rd.modules_load=nvme root=PARTUUID=%s" % linux)
    check("rd.modules_load=nvme: it is not taken as the root", log, ["block: the NVMe disk is read-only", "block: PARTUUID=%s not found" % linux], ["nvme", "stick", "other"])
    log = boot(elf, "all", "aios.disks=all root=PARTUUID=%s" % stick)
    check("aios.disks=all: root on USB, the NVMe disk is there", log,
          ["root: stick on /dev/sda2 ext4", "nvme0n1 nvme0n1p1 nvme0n1p2 nvme0n1p3", "write nvme0n1: yes (ro 0, 0)", "write sdb: yes (ro 0, 0)", "count: 4"] + good, [])
    log = boot(elf, "nvme", "root=/dev/nvme0n1p3")
    check("root on the NVMe disk by name", log, ["root: nvme on /dev/nvme0n1p3 ext4", "boot: win", "write nvme0n1: yes", "count: 1", "fsync: ok"] + good, ["stick", "other"])
    # 2 台めの virtio-blk と NVMe
    log = boot(elf, "more", "rd.modules_load=nvme root=PARTUUID=%s" % stick, ("virtio:stick", "nvme:nvme", "nvme:other"))
    check("two NVMe disks beside a virtio root are there, and nothing writes to them", log,
          ["root: stick on /dev/vda2 ext4", "disks: nvme0n1 nvme0n1p1 nvme0n1p2 nvme0n1p3 nvme1n1 nvme1n1p1 vda vda1 vda2 \n", "write vda: yes (ro 0, 0)",
           "write nvme0n1: Operation not permitted (ro 1, 1)", "write nvme1n1: Operation not permitted (ro 1, 1)"] + good, ["nvme", "other"])
    log = boot(elf, "more-hidden", "rd.modules_load=nvme root=PARTUUID=%s" % linux, ("virtio:other", "nvme:nvme"))
    check("... and are not taken as the root", log, ["block: PARTUUID=%s not found" % linux], ["nvme", "other"])
    log = boot(elf, "more-nvme", "root=/dev/nvme1n1p1", ("nvme:nvme", "nvme:other", "virtio:stick"))
    check("root on the second NVMe disk by name: the others are not written to", log,
          ["root: other on /dev/nvme1n1p1 ext4", "write nvme1n1: yes (ro 0, 0)", "write nvme0n1: Operation not permitted (ro 1, 1)", "write vda: Operation not permitted (ro 1, 1)"] + good, ["nvme", "stick"])
    log = boot(elf, "more-virtio", "aios.disks=all root=/dev/vdb1", ("virtio:stick", "virtio:other", "nvme:nvme"))
    check("root on the second virtio disk by name, aios.disks=all", log,
          ["root: other on /dev/vdb1 ext4", "write vda: yes (ro 0, 0)", "write vdb: yes (ro 0, 0)", "write nvme0n1: yes (ro 0, 0)"] + good, [])
    print("x86-disk: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
