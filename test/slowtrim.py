#!/usr/bin/env python3
# fstrim が、捨てるのに時間のかかるディスクを待つあいだ、ほかの人は止まらず、書いたものもそのまま残るか (test/slowtrim.c)。x86_64 の
# カーネルを QEMU で、TRIM だけがわざと遅いディスク (この中の小さな NBD のサーバー) につないで: virtio-blk、NVMe、SATA、
# USB の UAS (UNMAP) と、Bulk-Only (捨てられると言わないので、provisioning_mode に unmap と書いて)
#   python3 test/slowtrim.py [virtio] [nvme] [sata] [uas] [usb]     先に python3 test/x86-vm.py build (busybox)
#     AIOS_KERNEL に ELF があればそれを。しくじった数を終了コードで
# ディスクは、TRIM を受けとって MS ミリ秒あとに、そこをごみで埋めてから答える: 捨てているとちゅうのところに書いた人がいれば、その中身は
# こわれる (ドライバが、重なる要求を順に出すので、たいていは、書く人が捨て終わるまで待つだけ)。前は、大きなロックを持ったまま、みな捨て終わるまで回って待った (そのあいだ機械じゅうが止まった)。終わったら e2fsck も
import importlib.util
import os
import re
import shutil
import socket
import struct
import sys
import threading

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
vm = lc.vm
out = os.path.join(vm.top, "build", "slowtrim")
MS, EDGES = 100, 12
kvm = os.environ.get("AIOS_ACCEL", "kvm" if os.access("/dev/kvm", os.W_OK) else "tcg") == "kvm"
INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /w; sync
# (SATA の TRIM は、ほかの命令と並べて出せない。Bulk-Only は、どの命令も 1 つずつ)
grep -q alone /proc/cmdline && n=0 || n=6
# provisioning_mode と thin_provisioning と、queue/ の捨てる上限とかたまり
P=/sys/class/scsi_disk/0:0:0:0/provisioning_mode
modes() {
  got=$(for m in "" $1; do
    [ -z "$m" ] || echo $m > $P || echo no
    echo $(cat $P ${P%/*}/thin_provisioning; cd /sys/block/sda/queue; cat discard_max_bytes discard_granularity)
  done 2> /dev/null | tr '\n' '|')
  [ "$got" = "$2" ] && echo "ok $P" || echo "FAIL $P: $got"
}
U="4294966784 512"
grep -q usb /proc/cmdline && modes "unmap what disabled full unmap" "full 0 0 0|unmap 0 $U|no|unmap 0 $U|disabled 0 0 0|full 0 0 0|unmap 0 $U|"
grep -q uas=1 /proc/cmdline && modes "full unmap" "unmap 1 1073741824 4096|full 1 0 0|unmap 1 1073741824 4096|"
/t/slowtrim /w WAIT $n
echo "slowtrim: end"
poweroff -f
""".replace("WAIT", "300" if kvm else "1000")
DEVS = {
    "virtio": (["-device", "virtio-blk-pci,drive=d"], "/dev/vda"),
    "nvme": (["-device", "nvme,serial=1,drive=d"], "/dev/nvme0n1"),
    "sata": (["-device", "ide-hd,drive=d,bus=ide.0"], "/dev/sda rd.modules_load=ahci alone"),
    "uas": (["-device", "qemu-xhci", "-device", "usb-uas,id=u", "-device", "scsi-hd,drive=d,bus=u.0"], "/dev/sda aios.uas=1"),
    "usb": (["-device", "qemu-xhci", "-device", "usb-storage,drive=d"], "/dev/sda alone usb"),
}


def serve(path, f, trims):
    """NBD のサーバー (newstyle の固定のもの。1 つの相手)。TRIM だけは、MS ms あとに (ほかの要求はそのあいだも進む)"""
    s = socket.socket(socket.AF_UNIX)
    if os.path.exists(path):
        os.unlink(path)
    s.bind(path)
    s.listen(1)

    def run():
        c, _ = s.accept()
        r, lock = c.makefile("rb"), threading.Lock()
        c.sendall(b"NBDMAGICIHAVEOPT" + struct.pack(">H", 3))
        r.read(4)
        while True:
            h = r.read(16)
            if len(h) < 16:
                return
            _, opt, n = struct.unpack(">QII", h)
            r.read(n)
            rep = lambda t, d=b"": c.sendall(struct.pack(">QIII", 0x3E889045565A9, opt, t, len(d)) + d)
            if opt in (6, 7):  # INFO, GO
                rep(3, struct.pack(">HQH", 0, os.path.getsize(f), 1 | 4 | 32))  # HAS_FLAGS, SEND_FLUSH, SEND_TRIM
                rep(1)
                if opt == 7:
                    break
            else:
                rep(0x80000001)
        fd = os.open(f, os.O_RDWR)

        def answer(handle, data=b""):
            try:
                with lock:
                    c.sendall(struct.pack(">IIQ", 0x67446698, 0, handle) + data)
            except OSError:  # QEMU が終わった
                pass

        def drop(handle, off, n):
            for at in range(off, off + n, 1 << 20):
                os.pwrite(fd, b"\xdd" * min(1 << 20, off + n - at), at)
            answer(handle)

        while True:
            h = r.read(28)
            if len(h) < 28:
                return
            _, _, typ, handle, off, n = struct.unpack(">IHHQQI", h)
            if typ == 4:
                trims.append(n)
                # (はじめの EDGES 回は、そのあいだに書いて fsync し終わるように、長く)
                threading.Timer(MS / 1000 * (4 if len(trims) <= EDGES else 1), drop, (handle, off, n)).start()
                continue
            if typ == 1:
                os.pwrite(fd, r.read(n), off)
            answer(handle, os.pread(fd, n, off) if typ == 0 else b"")

    def until_gone():
        try:
            run()
        except OSError:  # QEMU が終わった
            pass

    threading.Thread(target=until_gone, daemon=True).start()
    return s


def main():
    names = sys.argv[1:] or list(DEVS)
    os.makedirs(out, exist_ok=True)
    kernel = vm.kernel()
    lc.out, lc.INIT = out, INIT
    img, bad = lc.build("slowtrim", junk=0), 0
    for n in names:
        dev, root = DEVS[n]
        disk, sock, trims = os.path.join(out, "disk.img"), "/tmp/slowtrim-%d" % os.getpid(), []
        shutil.copy(img, disk)
        s = serve(sock, disk, trims)
        text = lc.boot(kernel, disk, lambda d: ["-drive", "if=none,id=d,format=raw,cache=writeback,discard=unmap,file=nbd:unix:" + sock, *dev],
                       lambda b: b"slowtrim: end" in b or b"end Kernel panic" in b, 240, root=root)
        s.close()
        os.unlink(sock)
        open(os.path.join(out, n + ".log"), "w").write(text)
        lines = re.findall(r"^(?:ok|FAIL|slowtrim: \w+:).*", text, re.M)
        ok = "slowtrim: 0 failed" in text and len(trims) > 20 and not re.search("^FAIL", text, re.M)
        fsck = lc.fsck(disk, "-fy")
        print("%s %s: %d TRIMs of %d ms, %s\n  %s" % ("ok" if ok and not fsck else "FAIL", n, len(trims), MS, fsck or "e2fsck clean", "\n  ".join(lines or [lc.last_words(text)])), flush=True)
        bad += not ok or bool(fsck)
    os.remove(disk)
    os.remove(img)
    print("slowtrim: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
