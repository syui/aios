#!/usr/bin/env python3
# 1 つの fsync が、離れたところへの書きを、いくつも並べて出すか (test/widewrite.c、kernel/src/blkq.rs の many)。x86_64 のカーネルを QEMU で、
# 書きに 1 回 MS ms かかるが、いくつでもいっしょにできるディスク (この中の小さな NBD のサーバー) につないで: virtio-blk、NVMe、SATA、
# USB のストレージ
#   python3 test/widewrite.py [virtio] [nvme] [sata] [usb] [swap]     先に python3 test/x86-vm.py build (busybox)
#     AIOS_KERNEL に ELF があればそれを。しくじった数を終了コードで
# swap は、スワップへの追い出し (test/swapwide.c。virtio-blk で)。何も書かなければ、みな
# 見るもの: 並んだ数 (USB の BOT は、決まりで 1 つずつ。ほかは 4 つより多く、16 まで)、FLUSH が、出した書きのみな終わる前に出ないこと
# (data=ordered: 中身がディスクに着く前に、それを指すものをコミットしない)、中身
import importlib.util
import os
import re
import shutil
import socket
import struct
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("flushwait", os.path.join(here, "flushwait.py"))
fw = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fw)
lc, vm = fw.lc, fw.vm
out = os.path.join(vm.top, "build", "widewrite")
MS, ROUNDS = 3, 3
INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /w; sync
/t/%s
echo "latecut: done"
poweroff -f
"""


class Disk:
    """NBD のサーバー (newstyle の固定のもの。1 つの相手)。要求は、来たらすぐ、みないっしょに"""

    def __init__(self, path, f):
        self.lock, self.busy, self.most, self.early, self.on = threading.Lock(), 0, 0, 0, False
        self.f = open(f, "r+b", buffering=0)
        self.size = os.path.getsize(f)
        self.s = socket.socket(socket.AF_UNIX)
        if os.path.exists(path):
            os.unlink(path)
        self.s.bind(path)
        self.s.listen(1)
        threading.Thread(target=self.until_gone, daemon=True).start()

    def until_gone(self):
        try:
            self.run()
        except (BrokenPipeError, ConnectionResetError, OSError):  # QEMU が終わった
            pass

    def one(self, c, typ, handle, off, n, data):
        fd = self.f.fileno()
        if typ == 0:
            data = os.pread(fd, n, off)
        elif typ == 1:
            time.sleep(MS / 1000)
            os.pwrite(fd, data, off)
            data = b""
        with self.lock:
            self.busy -= typ == 1
            c.sendall(struct.pack(">IIQ", 0x67446698, 0, handle) + data)

    def run(self):
        c, _ = self.s.accept()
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
                rep(3, struct.pack(">HQH", 0, self.size, 1 | 4))  # HAS_FLAGS, SEND_FLUSH
                rep(1)
                if opt == 7:
                    break
            elif opt == 1:  # EXPORT_NAME
                c.sendall(struct.pack(">QH", self.size, 5) + b"\0" * 124)
                break
            else:
                rep(0x80000001)
        with ThreadPoolExecutor(64) as pool:
            while True:
                h = r.read(28)
                if len(h) < 28:
                    return
                _, _, typ, handle, off, n = struct.unpack(">IHHQQI", h)
                if typ == 2:
                    return
                data = r.read(n) if typ == 1 else b""
                with self.lock:
                    self.busy += typ == 1
                    if self.on:
                        self.most = max(self.most, self.busy)
                    self.early += typ == 3 and self.busy > 0
                pool.submit(self.one, c, typ, handle, off, n, data)


def main():
    names = sys.argv[1:] or [*fw.DEVS, "swap"]
    os.makedirs(out, exist_ok=True)
    kernel, bad = vm.kernel(), 0
    lc.out = out
    for n in names:
        prog, dev, root = ("swapwide", *fw.DEVS["virtio"]) if n == "swap" else ("widewrite", *fw.DEVS[n])
        lc.INIT = INIT % (prog + " /w" + ("" if n == "swap" else " %d" % ROUNDS))
        img = lc.build(prog, junk=0)
        disk, sock = os.path.join(out, "disk.img"), os.path.join("/tmp", "widewrite-%d" % os.getpid())
        shutil.copy(img, disk)
        d = Disk(sock, disk)

        def stop(b):
            d.on = b.count(b"WIDE begin") > b.count(b"WIDE end")
            return b"latecut: done" in b

        text = lc.boot(kernel, disk, lambda _: ["-drive", "if=none,id=d,format=raw,cache=writeback,file=nbd:unix:" + sock, *dev], stop, 300, root=root)
        d.s.close()
        os.unlink(sock)
        os.remove(disk)
        open(os.path.join(out, n + ".log"), "w").write(text)
        if n == "swap":
            took = re.findall(r"^round \d+: (\d+) ms", text, re.M)
            ok = "swapwide: 0 bad" in text and 4 < d.most <= 16
            print("%s swap: %d writes at once, %s ms%s" % ("ok" if ok else "FAIL", d.most, " ".join(took), "" if "swapwide: 0 bad" in text else ": " + " / ".join(text.strip().split("\n")[-3:])), flush=True)
            bad += not ok
            continue
        took = [int(x) for x in re.findall(r"pages apart: (\d+) ms", text)]
        ok = "widewrite: 0 failed" in text and len(took) == ROUNDS and not d.early and (d.most == 1 if n == "usb" else 4 < d.most <= 16)
        print("%s %s: %d writes at once, fsync took %s ms, %d flushes before the writes ended%s" % (
            "ok" if ok else "FAIL", n, d.most, " ".join(map(str, took)), d.early, "" if took else ": " + " / ".join(text.strip().split("\n")[-3:])), flush=True)
        bad += not ok
    os.remove(img)
    print("widewrite: %d failed" % bad)
    return bad


if __name__ == "__main__":
    sys.exit(main())
