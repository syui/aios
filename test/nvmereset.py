#!/usr/bin/env python3
# NVMe のしくじりから立ちなおるか (kernel/src/drivers/disk/nvme.rs の watch)。x86_64 のカーネルを QEMU で、わざとしくじるディスク
# (test/flushwait.py と同じく、この中の小さな NBD のサーバー) につないで
#   python3 test/nvmereset.py     先に python3 test/x86-vm.py build (busybox)。AIOS_KERNEL に ELF があればそれを。1 分ほど
#   - 答えが 33 秒来ない書きこみ: 30 秒で controller を起こしなおし、出しなおした書きこみと、待っていたほかの書きこみが終わる
#   - 2 回しくじる書きこみ: 出しなおして、fsync は成功
#   - 電源を切る前に、CC.SHN で知らせる (QEMU の trace)
import importlib.util
import os
import re
import shutil
import socket
import struct
import sys
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("latecut", os.path.join(here, "latecut.py"))
lc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lc)
vm = lc.vm
out = os.path.join(vm.top, "build", "nvmereset")
HANG, FAULTS = 33, 2
INIT = """#!/bin/sh
export PATH=/bin
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t tmpfs tmpfs /tmp
mkdir -p /w; sync
echo NVMEFAULT | dd of=/w/fault conv=fsync 2>/dev/null; echo "fault: $?"
(echo NVMEHANG | dd of=/w/hang conv=fsync 2>/dev/null; echo "hang: $?") &
sleep 1
for i in 1 2 3 4; do (dd if=/dev/zero of=/w/f$i bs=64k count=20 conv=fsync 2>/dev/null; echo "other: $?") & done
wait
echo 3 > /proc/sys/vm/drop_caches
echo "read: $(cat /w/fault /w/hang | tr '\\n' ' ')$(cat /w/f? | wc -c)"
cat /sys/class/nvme/nvme0/nvme0n1/diag/command_error_count
sync; mount -o remount,ro /
echo "nvmereset: done"
poweroff -f
"""


def serve(path, f, log):
    s = socket.socket(socket.AF_UNIX)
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
            else:
                rep(0x80000001)
        with open(f, "r+b", buffering=0) as d:
            while True:
                h = r.read(28)
                if len(h) < 28:
                    return
                _, _, typ, handle, off, n = struct.unpack(">IHHQQI", h)
                data, err = b"", 0
                d.seek(off)
                if typ == 0:
                    data = d.read(n)
                elif typ == 1:
                    data = r.read(n)
                    if b"NVMEFAULT\n" in data and log.count("fault") < FAULTS:
                        log.append("fault")
                        err = 5
                    elif b"NVMEHANG\n" in data and "hang" not in log:
                        log.append("hang")
                        time.sleep(HANG)
                    if not err:
                        d.write(data)
                    data = b""
                elif typ == 2:
                    return
                c.sendall(struct.pack(">IIQ", 0x67446698, err, handle) + data)

    def until_gone():
        try:
            run()
        except (BrokenPipeError, ConnectionResetError):  # QEMU が終わった
            pass

    threading.Thread(target=until_gone, daemon=True).start()
    return s


def main():
    os.makedirs(out, exist_ok=True)
    kernel = vm.kernel()
    lc.out, lc.INIT = out, INIT
    img, log = lc.build("flushwait", junk=0), []
    disk, sock = os.path.join(out, "disk.img"), os.path.join("/tmp", "nvmereset-%d" % os.getpid())
    shutil.copy(img, disk)
    s = serve(sock, disk, log)
    text = lc.boot(kernel, disk, lambda d: ["-drive", "if=none,id=d,format=raw,cache=writeback,file=nbd:unix:" + sock, "-device", "nvme,serial=1,drive=d", "-trace", "pci_nvme_mmio_shutdown*"],
                   lambda b: False, 150, root="/dev/nvme0n1")
    s.close()
    os.unlink(sock)
    open(os.path.join(out, "log"), "w").write(text)
    bad = 0

    def check(name, ok):
        nonlocal bad
        print("%s %s" % ("ok" if ok else "FAIL", name), flush=True)
        bad += not ok

    check("the disk made %d faults and a stall" % log.count("fault"), log.count("fault") == FAULTS and "hang" in log)
    check("the write that failed %d times" % FAULTS, "fault: 0" in text)
    check("the reset after 30 seconds", len(re.findall("I/O timeout, CSTS .*resetting the controller", text)) == 1 and "nvme0: the controller is back" in text)
    check("the write that had no answer", "hang: 0" in text)
    check("the writes that waited", text.count("other: 0") == 4)
    check("no command failed in the end", "\n0\nnvmereset: done" in text and "failed (status" not in text)
    check("the data", "read: NVMEFAULT NVMEHANG %d" % (4 * 20 * 65536) in text)
    check("the shutdown notice", "pci_nvme_mmio_shutdown_set" in text and "did not shut down" not in text)
    left = lc.fsck(disk, "-fn")
    check("e2fsck " + " / ".join(left[:3]), not left)
    print("nvmereset: %d failed (the log is build/nvmereset/log)" % bad)
    return bad


sys.exit(main())
