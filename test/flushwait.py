#!/usr/bin/env python3
# fsync が、ディスクの FLUSH を待ってから返るか (test/flushwait.c)。x86_64 のカーネルを QEMU で、FLUSH だけがわざと遅いディスク
# (この中の小さな NBD のサーバー) につないで: virtio-blk、NVMe、SATA、USB のストレージ
#   python3 test/flushwait.py [virtio] [nvme] [sata] [usb]     先に python3 test/x86-vm.py build (busybox)
#     AIOS_KERNEL に ELF があればそれを。しくじった数を終了コードで
# 「SYNC 人 回」と言われたときに、その中身 (FLUSHWAIT 人 回) を書き終えたあとに始まった FLUSH が、もう終わっているか。
# 「REAP ms」(fdatasync を待つスレッドのいるプロセスが終わってから、親の waitpid が返るまで) が FLUSH の半分より長いか
import glob
import importlib.util
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
vm = lc.vm
out = os.path.join(vm.top, "build", "flushwait")
MS, TIMES = 100, 25
INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /w; sync
/t/flushwait /w %d
/t/flushwait /w reap
echo "latecut: done"
poweroff -f
""" % TIMES
DEVS = {
    "virtio": (["-device", "virtio-blk-pci,drive=d"], "/dev/vda"),
    "nvme": (["-device", "nvme,serial=1,drive=d"], "/dev/nvme0n1"),
    "sata": (["-device", "ide-hd,drive=d,bus=ide.0"], "/dev/sda rd.modules_load=ahci"),
    "usb": (["-device", "qemu-xhci", "-device", "usb-storage,drive=d"], "/dev/sda"),
}


def serve(path, f, wrote, flushes):
    """NBD のサーバー (newstyle の固定のもの。1 つの相手): FLUSH に MS ms かける。wrote に、中身 (人, 回) を書き終えた時刻、
    flushes に FLUSH の (始め, 終わり)"""
    s = socket.socket(socket.AF_UNIX)
    if os.path.exists(path):
        os.unlink(path)
    s.bind(path)
    s.listen(1)
    size = os.path.getsize(f)

    def run():
        c, _ = s.accept()
        r = c.makefile("rb")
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
                rep(3, struct.pack(">HQH", 0, size, 1 | 4))  # HAS_FLAGS, SEND_FLUSH
                rep(1)
                if opt == 7:
                    break
            elif opt == 1:  # EXPORT_NAME
                c.sendall(struct.pack(">QH", size, 5) + b"\0" * 124)
                break
            else:
                rep(0x80000001)
        with open(f, "r+b", buffering=0) as d:
            while True:
                h = r.read(28)
                if len(h) < 28:
                    return
                _, _, typ, handle, off, n = struct.unpack(">IHHQQI", h)
                data = b""
                if typ == 0:
                    d.seek(off)
                    data = d.read(n)
                elif typ == 1:
                    d.seek(off)
                    data = r.read(n)
                    d.write(data)
                    time.sleep(0.004)  # ほかの人たちの fsync が、書いている途中に来るように
                    for m in re.finditer(rb"FLUSHWAIT (\d+) (\d+)\n", data):
                        wrote.setdefault((int(m.group(1)), int(m.group(2))), time.time())
                    data = b""
                elif typ == 3:
                    t = time.time()
                    time.sleep(MS / 1000)
                    flushes.append((t, time.time()))
                elif typ == 2:
                    return
                c.sendall(struct.pack(">IIQ", 0x67446698, 0, handle) + data)

    def until_gone():
        try:
            run()
        except (BrokenPipeError, ConnectionResetError):  # QEMU が終わった
            pass

    threading.Thread(target=until_gone, daemon=True).start()
    return s


def main():
    names = sys.argv[1:] or list(DEVS)
    os.makedirs(out, exist_ok=True)
    kernel = vm.kernel()
    lc.out, lc.INIT = out, INIT
    img, bad = lc.build("flushwait", junk=0), 0
    for n in names:
        dev, root = DEVS[n]
        disk, sock = os.path.join(out, "disk.img"), os.path.join("/tmp", "flushwait-%d" % os.getpid())
        shutil.copy(img, disk)
        wrote, flushes, seen, early, waits = {}, [], [0], [], []
        s = serve(sock, disk, wrote, flushes)

        def stop(b):
            now, lines = time.time(), b[seen[0]:]
            lines = lines[:lines.rfind(b"\n") + 1]
            seen[0] += len(lines)
            for m in re.finditer(rb"SYNC (\d+) (\d+) (\d+)\r?\n", lines):
                k, w = (int(m.group(1)), int(m.group(2))), int(m.group(3))
                waits.append(w)
                if k not in wrote or not any(x >= wrote[k] and y <= now for x, y in flushes):
                    early.append("%d %d" % k)
            return b"latecut: done" in b

        text = lc.boot(kernel, disk, lambda d: ["-drive", "if=none,id=d,format=raw,cache=writeback,file=nbd:unix:" + sock, *dev], stop, 300, root=root)
        s.close()
        os.unlink(sock)
        open(os.path.join(out, n + ".log"), "w").write(text)
        reap = re.search(r"REAP (\d+)", text)
        reaped = int(reap.group(1)) if reap else -1
        ok = "flushwait: 0 writers failed" in text and len(waits) == 8 * TIMES and not early and reaped >= MS // 2
        print("%s %s: %d of %d fdatasync came back before the flush (%d flushes of %d ms, a wait of %.0f ms), waitpid waited %d ms for the thread in fdatasync%s" % (
            "ok" if ok else "FAIL", n, len(early), len(waits), len(flushes), MS, sum(waits) / max(1, len(waits)), reaped, "" if waits else ": " + " / ".join(text.strip().split("\n")[-3:])), flush=True)
        bad += not ok
    print("flushwait: %d failed" % bad)
    return min(bad, 125)


if __name__ == "__main__":
    sys.exit(main())
